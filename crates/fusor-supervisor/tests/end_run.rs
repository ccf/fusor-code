//! The end of a run (Task 19): the `-p` end-of-run sequence from the lead's wait (sync,
//! final gates, the `Final` landing) and `Supervisor::end_run` for a finished, limited or
//! interrupted run, with fake providers, a fixture repo and a scripted user.

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::sup::*;
use fusor_agent::{Pause, TurnOutcome};
use fusor_protocol::LogEvent;
use fusor_protocol::critic::Work;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandMode, LandingId, LandingKind};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{Flag, GitSha, TaskBrief, TaskId, TaskState};
use fusor_supervisor::landing::{LandingState, Landings, Resolution, Resolver};
use fusor_supervisor::{RunEnd, RunReport};
use serde_json::json;
use tokio_util::sync::CancellationToken;

// ---- helpers ----

/// Waits up to 90 s for `f`.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(90);
    while !f() {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A `-p` run (`--land in-place` unless `land` says otherwise) over `repo`, with `allow`
/// added to the default allow rules.
async fn p_run(repo: Repo, land: LandMode, approve: bool, allow: &[&str]) -> H {
    let mut o = Opts {
        attended: false,
        approve_exec_config: approve,
        land,
        ..Opts::default()
    };
    o.allow.extend(allow.iter().map(|a| a.to_string()));
    H::try_new(repo, o).await.unwrap()
}

/// A sidekick script writing each `(path, content)` (reading it first when the repo has it),
/// running each Bash command, then reporting Done.
fn script(
    files: &[(&str, &str)],
    bash: &[&str],
    read_first: &[&str],
) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    let mut s = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        if read_first.contains(p) {
            s.push(call(&format!("r{i}"), "Read", json!({"file_path": p})));
        }
        s.push(call(
            &format!("w{i}"),
            "Write",
            json!({"file_path": p, "content": c}),
        ));
    }
    for (i, b) in bash.iter().enumerate() {
        s.push(call(&format!("b{i}"), "Bash", json!({ "command": b })));
    }
    s.push(call("rep", "Report", report("done")));
    s
}

/// Starts `task` on a new step with brief `b`, its sidekick running `files` and `bash`, and
/// waits until its result has reached Review.
async fn to_review(
    h: &H,
    task: &str,
    files: &[(&str, &str)],
    bash: &[&str],
    read_first: &[&str],
    b: &TaskBrief,
) {
    h.router.sidekick(task, script(files, bash, read_first));
    let s = h.add_step(&format!("step of {task}")).await;
    let out = h.start(&s, b).await;
    assert!(!out.is_error, "{}", out.content);
    let n: u32 = task[1..].parse().unwrap();
    h.until_state_within(n, TaskState::Review, 90).await;
    until(&format!("{task}'s result"), || {
        h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { task: t, .. } if *t == TaskId(n)))
    })
    .await;
}

/// [`to_review`], then the lead accepts it and it merges.
async fn merge(
    h: &H,
    task: &str,
    files: &[(&str, &str)],
    bash: &[&str],
    read_first: &[&str],
    b: &TaskBrief,
) {
    to_review(h, task, files, bash, read_first, b).await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": task}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    let n: u32 = task[1..].parse().unwrap();
    h.until_state_within(n, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    // The lead reads what came in: its result and its merge.
    drain(h).await;
}

/// Takes every event queued for the lead, as its next safe point does.
async fn drain(h: &H) {
    h.inbox.at_safe_point().await;
}

/// A brief over `files` accepted by `test -f <first>`.
fn brief_for(files: &[&str]) -> TaskBrief {
    common::brief(files, &[&format!("test -f {}", files[0])], false)
}

/// The lead ends its turn: what its inbox gives, within 60 s. The end of a run runs a sync,
/// a gate run and a landing inside the wait, which a loaded machine slows; the two tests the
/// brief bounds at 10 s keep their own bound around the end of the run.
async fn end_turn(h: &H) -> Option<Vec<fusor_agent::LeadEvent>> {
    tokio::time::timeout(
        Duration::from_secs(60),
        h.inbox.wait(Pause::EndTurn, &CancellationToken::new()),
    )
    .await
    .expect("the wait did not answer within 60 s")
}

fn user_file(h: &H, p: &str) -> Option<String> {
    fs::read_to_string(h.repo.user.join(p)).ok()
}

fn tip(h: &H) -> GitSha {
    h.repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap()
}

fn state(h: &H, id: u32) -> LandingState {
    h.sup
        .landings()
        .list()
        .into_iter()
        .find(|l| l.id == LandingId(id))
        .unwrap_or_else(|| panic!("no landing L{id}"))
        .state
}

fn finals(j: &[JournalEntry]) -> Vec<LandingId> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::LandingQueued {
                landing,
                kind: LandingKind::Final { .. },
            } => Some(*landing),
            _ => None,
        })
        .collect()
}

/// The bound on an end of run that must not loop or wait on the lead (the brief's 10 s).
/// Raised to 30 s: a loop never ends, so any bound shows one, and at load averages of 50 and
/// more a sync, a gate run and a landing take over 10 s here (fix round 1).
const END_BOUND: Duration = Duration::from_secs(30);

/// A file of nine numbered lines.
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

fn lines_with(n: usize, text: &str) -> String {
    LINES
        .lines()
        .enumerate()
        .map(|(i, l)| {
            if i + 1 == n {
                format!("{text}\n")
            } else {
                format!("{l}\n")
            }
        })
        .collect()
}

async fn end(h: &H, why: RunEnd) -> RunReport {
    tokio::time::timeout(Duration::from_secs(120), h.sup.end_run(why))
        .await
        .expect("end_run did not finish within 120 s")
}

// ---- the final gates ----

#[tokio::test(flavor = "multi_thread")]
async fn final_gate_wake_can_produce_the_first_lead_edit_before_one_answer() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = H::try_new(
        Repo::with(&[("keep.txt", "original\n")]),
        Opts {
            attended: false,
            land: LandMode::InPlace,
            allow: vec!["Bash(cat keep.txt)".into(), "Write".into()],
            critic: Some(critic.clone()),
            lead: vec![
                common::sup::end("HIDDEN_GATE_DRAFT"),
                call(
                    "fix",
                    "Write",
                    json!({"file_path":"keep.txt", "content":"repaired\n"}),
                ),
                common::sup::end("gates repaired"),
            ],
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    let b = common::brief(&["done.txt"], &["cat keep.txt"], false);
    merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &b).await;
    // The deletion predates this request. The first answer has no lead diff,
    // but the sync reveals that a final gate now needs the lead's help.
    fs::remove_file(h.repo.user.join("keep.txt")).unwrap();
    let store = h.repo.store.clone();
    let id = *h.lead.id();
    let checked = critic.clone();
    h.sup
        .set_after_final_gates_for_tests(Some(Box::new(move || {
            assert!(
                checked
                    .requests()
                    .iter()
                    .any(|r| request_text(r).contains("+repaired"))
            );
            assert!(
                store
                    .read_log(&id)
                    .unwrap()
                    .iter()
                    .all(|r| !matches!(r.event, LogEvent::ReplyReleased { .. }))
            );
        })));
    let outcome = h.run_lead("finish the repair").await;
    assert_eq!(
        outcome,
        TurnOutcome::Completed {
            text: "gates repaired".into()
        }
    );
    assert_eq!(final_gates(&h.journal()), vec![false, true]);
    assert_eq!(user_file(&h, "done.txt").as_deref(), Some("done\n"));
    assert!(request_text(&h.router.lead.requests()[1]).contains("final_gates"));
    let log = h.repo.store.read_log(&id).unwrap();
    assert!(
        !serde_json::to_string(&log)
            .unwrap()
            .contains("HIDDEN_GATE_DRAFT")
    );
    assert!(!log.iter().any(|r| matches!(
        r.event,
        LogEvent::CriticSkipped {
            work: Work::Request { .. },
            ..
        }
    )));
    let answers: Vec<_> = log
        .iter()
        .filter_map(|r| match &r.event {
            LogEvent::ReplyReleased { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(answers, ["gates repaired"]);
    assert!(!end(&h, RunEnd::Done).await.needs_you());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_reminder_precedes_the_leads_own_review_and_is_not_repeated() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = H::new(Opts {
        critic: Some(critic.clone()),
        lead: vec![
            call(
                "write",
                "Write",
                json!({"file_path":"mine.txt", "content":"lead only\n"}),
            ),
            common::sup::end("progress"),
            common::sup::end("leaving it for later"),
        ],
        ..Opts::default()
    })
    .await;
    to_review(
        &h,
        "t1",
        &[("done.txt", "delegated\n")],
        &[],
        &[],
        &done_brief(),
    )
    .await;
    drain(&h).await;
    let earlier = critic.clone();
    h.router.before("lead", 3, move || {
        assert!(
            !earlier
                .requests()
                .iter()
                .any(|r| request_text(r).contains("mine.txt"))
        );
    });
    assert_eq!(
        h.run_lead("write mine.txt").await,
        TurnOutcome::Completed {
            text: "leaving it for later".into()
        }
    );
    let lead = h.router.lead.requests();
    assert_eq!(lead.len(), 3);
    assert!(request_text(&lead[2]).contains("These tasks wait for your decision"));
    let requests = critic.requests();
    let direct = request_text(requests.last().unwrap());
    assert!(
        direct.contains("write mine.txt") && direct.contains("+lead only"),
        "{direct}"
    );
    assert!(!direct.contains("delegated") && !direct.contains("These tasks wait"));
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_sidekick_or_a_query_allows_review_of_the_leads_own_changes() {
    for query in [false, true] {
        let critic = critic_provider(&[NO_ISSUES]);
        let h = H::new(Opts {
            critic: Some(critic.clone()),
            lead: vec![
                call(
                    "write",
                    "Write",
                    json!({"file_path":"own.txt", "content":"direct edit\n"}),
                ),
                common::sup::end("answer"),
            ],
            ..Opts::default()
        })
        .await;
        if query {
            let mut brief = common::brief(&[], &[], false);
            brief.kind = fusor_protocol::task::TaskKind::Query;
            brief.goal = "A private question".into();
            h.router
                .sidekick("t1", vec![call("r", "Report", report("a scout result"))]);
            let step = h.add_step("look around").await;
            assert!(!h.start(&step, &brief).await.is_error);
            h.until_state_within(1, TaskState::Delivered, 60).await;
        }
        assert_eq!(
            h.run_lead("do it here").await,
            TurnOutcome::Completed {
                text: "answer".into()
            }
        );
        let sent = critic.requests();
        assert_eq!(sent.len(), 1);
        let body = request_text(&sent[0]);
        assert!(
            body.contains("do it here") && body.contains("+direct edit"),
            "{body}"
        );
        assert!(!body.contains("private question") && !body.contains("a scout result"));
        assert_eq!(
            request_text(&h.router.lead.requests()[1]).contains("a scout result"),
            query
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupt_during_final_checks_keeps_the_answer_private_and_shutdown_does_not_review() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = H::new(Opts {
        attended: false,
        land: LandMode::InPlace,
        critic: Some(critic.clone()),
        lead: vec![common::sup::end("HIDDEN_INTERRUPTED_DRAFT")],
        ..Opts::default()
    })
    .await;
    merge(
        &h,
        "t1",
        &[("done.txt", "ready\n")],
        &[],
        &[],
        &done_brief(),
    )
    .await;
    let before = critic.requests().len();
    let interrupt = h.cancel.clone();
    h.sup
        .set_after_final_gates_for_tests(Some(Box::new(move || interrupt.cancel())));
    let (outcome, fallback) = h
        .lead_session()
        .run_with_fallback("finish".into(), h.cancel.clone())
        .await;
    assert_eq!(outcome, TurnOutcome::Interrupted);
    assert!(fallback.is_none());
    end(&h, RunEnd::Interrupted).await;
    assert_eq!(critic.requests().len(), before);
    assert_eq!(user_file(&h, "done.txt"), None);
    let log = h.repo.store.read_log(h.lead.id()).unwrap();
    assert!(
        !log.iter()
            .any(|r| matches!(r.event, LogEvent::ReplyReleased { .. }))
    );
    assert!(
        !serde_json::to_string(&log)
            .unwrap()
            .contains("HIDDEN_INTERRUPTED_DRAFT")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn final_gate_failure_adds_lead_step_and_reruns_once() {
    // t1's acceptance passes when it merges; the lead's own edit (in place, synced at the
    // end) then breaks it at the tip.
    let h = p_run(
        Repo::with(&[("keep.txt", "k\n")]),
        LandMode::InPlace,
        false,
        &["Bash(cat keep.txt)"],
    )
    .await;
    let b = common::brief(&["done.txt"], &["cat keep.txt"], false);
    merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &b).await;
    fs::remove_file(h.repo.user.join("keep.txt")).unwrap();
    // The first failure: an event names the failing command, with a lead-owned step.
    let ev = end_turn(&h).await.expect("the lead is woken");
    let text: String = ev.iter().map(|e| e.text.clone()).collect();
    assert!(
        text.contains("kind=\"final_gates\" state=\"failed\""),
        "{text}"
    );
    assert!(text.contains("cat keep.txt"), "{text}");
    let j = h.journal();
    let steps: Vec<&PlanEntry> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::Plan {
                entry:
                    e @ PlanEntry::Add {
                        lead_owned: true, ..
                    },
            } => Some(e),
            _ => None,
        })
        .collect();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(matches!(steps[0], PlanEntry::Add { text, .. } if text.contains("cat keep.txt")));
    let fg = |j: &[JournalEntry]| {
        j.iter()
            .filter_map(|e| match e {
                JournalEntry::FinalGates { passed, .. } => Some(*passed),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(fg(&j), vec![false]);
    // The lead ends its turn without fixing it: the gates run once more, fail, and the run
    // ends with nothing landed.
    assert!(end_turn(&h).await.is_none());
    let j = h.journal();
    assert_eq!(fg(&j), vec![false, false]);
    assert!(finals(&j).is_empty(), "a Final was queued");
    // No third run, however often the lead ends its turn.
    assert!(end_turn(&h).await.is_none());
    assert_eq!(fg(&h.journal()), vec![false, false]);
    let r = end(&h, RunEnd::Done).await;
    assert!(r.final_gates_failed, "{r:?}");
    assert!(r.needs_you());
    assert_eq!(user_file(&h, "done.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn final_gate_fix_rounds_follow_the_limit() {
    // Final review m3: `Limits.final_gate_fix_rounds` sets how many times a failure wakes the
    // lead before the run ends with nothing landed.
    for rounds in [0u8, 2] {
        let mut o = Opts {
            attended: false,
            land: LandMode::InPlace,
            ..Opts::default()
        };
        o.allow.push("Bash(cat keep.txt)".into());
        o.limits.final_gate_fix_rounds = rounds;
        let h = H::try_new(Repo::with(&[("keep.txt", "k\n")]), o)
            .await
            .unwrap();
        let b = common::brief(&["done.txt"], &["cat keep.txt"], false);
        merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &b).await;
        fs::remove_file(h.repo.user.join("keep.txt")).unwrap();
        for round in 0..rounds {
            let ev = end_turn(&h)
                .await
                .unwrap_or_else(|| panic!("rounds {rounds}: round {round} woke no lead"));
            assert!(
                ev.iter()
                    .any(|e| e.text.contains("kind=\"final_gates\" state=\"failed\"")),
                "{ev:?}"
            );
        }
        assert!(end_turn(&h).await.is_none(), "rounds {rounds}");
        let r = end(&h, RunEnd::Done).await;
        assert!(r.final_gates_failed, "{r:?}");
        let passes: Vec<bool> = final_gates(&h.journal());
        assert_eq!(
            passes,
            vec![false; usize::from(rounds) + 1],
            "rounds {rounds}"
        );
        assert_eq!(user_file(&h, "done.txt"), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn final_gates_have_their_own_run_and_logs() {
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let before: Vec<u32> = h
        .journal()
        .iter()
        .filter_map(|e| match e {
            JournalEntry::GateRun { n, .. } => Some(*n),
            _ => None,
        })
        .collect();
    assert!(end_turn(&h).await.is_none());
    let j = h.journal();
    // A gate run of its own, with the next `<n>`, `task: None`, at the tip, before
    // `FinalGates`.
    let (at, n, commit) = j
        .iter()
        .enumerate()
        .find_map(|(i, e)| match e {
            JournalEntry::GateRun {
                n,
                task: None,
                commit,
            } => Some((i, *n, commit.clone())),
            _ => None,
        })
        .expect("a final gate run");
    assert_eq!(n, before.iter().max().unwrap() + 1);
    let (fat, logs) = j
        .iter()
        .enumerate()
        .find_map(|(i, e)| match e {
            JournalEntry::FinalGates {
                passed: true,
                tip: t,
                logs,
                ..
            } if *t == commit => Some((i, logs.clone())),
            _ => None,
        })
        .expect("FinalGates at the run's commit");
    assert!(fat > at);
    // Its logs are lead blobs labelled `gate_log`, readable in the lead session.
    assert!(!logs.is_empty());
    for l in &logs {
        let (_, label) = h.stored.get(&l.sha256).expect("a stored blob");
        assert_eq!(label.as_deref(), Some("gate_log"));
        h.repo
            .store
            .get_blob(&h.lead.id().to_string().parse().unwrap(), l, None)
            .unwrap();
    }
    // No task directory holds a log of that run.
    let name = format!("gate-{n}-");
    for (p, _) in all_files(h.sup.tasks_root()) {
        let f = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!f.starts_with(&name), "{}", p.display());
    }
    // Its marker was journalled as `<session>/g<n>`.
    let mark = format!("{}/g{n}", h.lead_id());
    assert!(
        j.iter()
            .any(|e| matches!(e, JournalEntry::MarkCreated { mark: m, .. } if *m == mark))
    );
    // And the Final landed.
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "done.txt").as_deref(), Some("done\n"));
}

// ---- the Final landing ----

async fn folder_with_merge(land: LandMode) -> H {
    let h = H::folder(
        Opts {
            attended: false,
            land,
            ..Opts::default()
        },
        false,
    )
    .await;
    merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &done_brief()).await;
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_final_checks_precede_hold_or_in_place_landing() {
    for mode in [LandMode::Hold, LandMode::InPlace] {
        let h = folder_with_merge(mode).await;
        fs::write(h.repo.user.join("lead.txt"), "lead\n").unwrap();
        let result = end(&h, RunEnd::Done).await;
        assert_eq!(result.needs_you(), mode == LandMode::Hold, "{result:?}");
        let j = h.journal();
        let checked = j
            .iter()
            .position(|e| matches!(e, JournalEntry::FinalGates { passed: true, .. }))
            .unwrap();
        let queued = j
            .iter()
            .position(|e| matches!(e, JournalEntry::LandingQueued { .. }))
            .unwrap();
        assert!(checked < queued);
        assert_eq!(user_file(&h, "lead.txt").as_deref(), Some("lead\n"));
        if mode == LandMode::Hold {
            assert_eq!(state(&h, 1), LandingState::Held(HoldReason::Requested));
            assert_eq!(user_file(&h, "done.txt"), None);
            assert!(
                !j.iter()
                    .any(|e| matches!(e, JournalEntry::LandingIntent { .. }))
            );
        } else {
            assert_eq!(state(&h, 1), LandingState::Landed);
            assert_eq!(user_file(&h, "done.txt").as_deref(), Some("done\n"));
        }
        assert!(!h.repo.user.join(".git").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_a_folder_hold_after_initialization_cannot_authorize_a_future_retry() {
    let h = folder_with_merge(LandMode::Hold).await;
    let report = end(&h, RunEnd::Done).await;
    assert_eq!(report.held, vec![LandingId(1)]);
    common::git(&h.repo.home, &h.repo.user, &["init", "-q", "-b", "main"]);
    let result = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Apply, Resolver::User)
        .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(state(&h, 1), LandingState::Held(HoldReason::Requested));
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingApproved { .. }))
    );
    assert_eq!(user_file(&h, "done.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retired_folder_base_is_held_without_a_final_gate_checkout() {
    let h = folder_with_merge(LandMode::InPlace).await;
    fs::write(h.repo.user.join(".fusorignore"), "done.txt\n").unwrap();
    let result = end(&h, RunEnd::Done).await;
    assert_eq!(result.held, vec![LandingId(1)]);
    let j = h.journal();
    assert!(!j.iter().any(|e| matches!(
        e,
        JournalEntry::GateRun { task: None, .. } | JournalEntry::LandingIntent { .. }
    )));
    assert_eq!(user_file(&h, "done.txt"), None);
    fs::remove_file(h.repo.user.join(".fusorignore")).unwrap();
    assert_unchecked_final_stays_held(&h).await;
}

async fn assert_unchecked_final_stays_held(h: &H) {
    let reopened = Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &h.lead_id().parse().unwrap(),
    )
    .unwrap();
    for l in [h.sup.landings(), &reopened] {
        let result = l
            .resolve(LandingId(1), Resolution::Apply, Resolver::User)
            .await;
        assert!(result.is_err(), "{result:?}");
        assert_eq!(user_file(h, "done.txt"), None);
    }
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingApproved { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_committed_root_or_branch_blocks_final_gates_and_later_approval() {
    for replace in [true, false] {
        let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
        merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &done_brief()).await;
        let root = &h.repo.user;
        let old = root.with_file_name("previous");
        if replace {
            fs::rename(root, &old).unwrap();
            fs::create_dir(root).unwrap();
        } else {
            common::git(&h.repo.home, root, &["checkout", "-q", "-b", "other"]);
        }
        let result = end(&h, RunEnd::Done).await;
        assert_eq!(result.held, vec![LandingId(1)]);
        assert!(!h.journal().iter().any(|e| matches!(
            e,
            JournalEntry::GateRun { task: None, .. } | JournalEntry::LandingIntent { .. }
        )));
        if replace {
            fs::remove_dir(root).unwrap();
            fs::rename(&old, root).unwrap();
        } else {
            common::git(&h.repo.home, root, &["checkout", "-q", "main"]);
        }
        assert_unchecked_final_stays_held(&h).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn land_hold_records_a_held_final_landing() {
    let h = p_run(Repo::new(), LandMode::Hold, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let before = h.repo.root.join("before");
    let _ = before;
    assert!(end_turn(&h).await.is_none());
    let j = h.journal();
    assert_eq!(finals(&j), vec![LandingId(1)]);
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::LandingHeld {
            landing: LandingId(1),
            reason: HoldReason::Requested,
            ..
        }
    )));
    assert!(
        !j.iter()
            .any(|e| matches!(e, JournalEntry::LandingIntent { .. }))
    );
    assert_eq!(user_file(&h, "done.txt"), None);
    let r = end(&h, RunEnd::Done).await;
    assert_eq!(r.held, vec![LandingId(1)]);
    assert!(r.needs_you());
    // Idempotent.
    assert_eq!(end(&h, RunEnd::Done).await, r);
}

#[tokio::test(flavor = "multi_thread")]
async fn final_landing_holds_on_union_of_merged_flags() {
    let repo = Repo::with(&[("tests/a_test.rs", "x\n")]);
    let h = p_run(
        repo,
        LandMode::InPlace,
        false,
        &["Bash(rm tests/a_test.rs)"],
    )
    .await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &["rm tests/a_test.rs"],
        &[],
        &common::brief(
            &["done.txt", "tests/a_test.rs"],
            &["test -f done.txt"],
            true,
        ),
    )
    .await;
    merge(
        &h,
        "t2",
        &[("two.txt", "2\n")],
        &[],
        &[],
        &brief_for(&["two.txt"]),
    )
    .await;
    assert!(end_turn(&h).await.is_none());
    match state(&h, 1) {
        LandingState::Held(HoldReason::Flagged(f)) => assert!(
            f.contains(&Flag::RemovedTest {
                path: "tests/a_test.rs".into()
            }),
            "{f:?}"
        ),
        other => panic!("the Final is {other:?}"),
    }
    assert_eq!(user_file(&h, "tests/a_test.rs").as_deref(), Some("x\n"));
    assert_eq!(user_file(&h, "done.txt"), None);
    assert!(end(&h, RunEnd::Done).await.needs_you());
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_exec_config_lands_exec_config_but_still_holds_removed_test() {
    // With the flag, a build script's change merges (approved up front) and the Final lands.
    let h = p_run(Repo::new(), LandMode::InPlace, true, &[]).await;
    merge(
        &h,
        "t1",
        &[("build.rs", "fn main() {}\n"), ("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt", "build.rs"]),
    )
    .await;
    assert!(end_turn(&h).await.is_none());
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "build.rs").as_deref(), Some("fn main() {}\n"));
    assert!(!end(&h, RunEnd::Done).await.needs_you());
    // Again with a removed test merged too: the Final is held for that alone.
    let repo = Repo::with(&[("tests/a_test.rs", "x\n")]);
    let h = p_run(repo, LandMode::InPlace, true, &["Bash(rm tests/a_test.rs)"]).await;
    merge(
        &h,
        "t1",
        &[("build.rs", "fn main() {}\n"), ("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt", "build.rs"]),
    )
    .await;
    merge(
        &h,
        "t2",
        &[("two.txt", "2\n")],
        &["rm tests/a_test.rs"],
        &[],
        &common::brief(&["two.txt", "tests/a_test.rs"], &["test -f two.txt"], true),
    )
    .await;
    assert!(end_turn(&h).await.is_none());
    match state(&h, 1) {
        LandingState::Held(HoldReason::Flagged(f)) => assert_eq!(
            f,
            vec![Flag::RemovedTest {
                path: "tests/a_test.rs".into()
            }]
        ),
        other => panic!("the Final is {other:?}"),
    }
    assert_eq!(user_file(&h, "build.rs"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_content_holds_the_final_landing_even_with_approve_exec_config() {
    // Ruling S11: `--approve-exec-config` approves the build script, never a secret, so the
    // Final is held for the secret alone and nothing it covers lands.
    let h = p_run(Repo::new(), LandMode::InPlace, true, &[]).await;
    let key = ["AKIA", "FAKEEXAMPLE00000"].concat();
    let content = format!("pub const KEY: &str = \"{key}\";\n");
    merge(
        &h,
        "t1",
        &[("build.rs", "fn main() {}\n"), ("src/config.rs", &content)],
        &[],
        &[],
        &brief_for(&["src/config.rs", "build.rs"]),
    )
    .await;
    assert!(end_turn(&h).await.is_none());
    match state(&h, 1) {
        LandingState::Held(HoldReason::Flagged(f)) => assert_eq!(
            f,
            vec![Flag::SecretContent {
                path: "src/config.rs".into(),
                kind: "aws_access_key_id".into()
            }]
        ),
        other => panic!("the Final is {other:?}"),
    }
    assert_eq!(user_file(&h, "src/config.rs"), None);
    assert_eq!(user_file(&h, "build.rs"), None);
    assert!(end(&h, RunEnd::Done).await.needs_you());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_final_needs_you_and_is_journalled() {
    // Carried item 3: a commit on the integration branch that no recorded merge, sync or
    // revert explains refuses the Final, with nothing queued; the run needs a person, and
    // the refusal is journalled where `fusor land list` reads it.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let t = tip(&h);
    let name = format!("refs/fusor/test/{}/stray", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {t}\n\
         M 100644 inline \"stray.txt\"\ndata 2\ns\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let c = h.repo.harness.resolve(&name).unwrap().unwrap();
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &c, Some(&t))
        .unwrap();
    assert!(end_turn(&h).await.is_none());
    let j = h.journal();
    assert!(finals(&j).is_empty());
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::FinalRefused { tip, tasks, .. } if *tip == c && *tasks == vec![TaskId(1)]
    )));
    let r = end(&h, RunEnd::Done).await;
    assert!(r.final_refused.is_some(), "{r:?}");
    assert!(r.needs_you());
    assert_eq!(user_file(&h, "done.txt"), None);
    assert_eq!(user_file(&h, "stray.txt"), None);
    // `fusor land list` reads it from the journal.
    let session: fusor_store::SessionId = h.lead_id().parse().unwrap();
    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &session,
    )
    .unwrap();
    assert_eq!(opened.refused().len(), 1);
    assert_eq!(opened.refused()[0].tip, c);
}

// ---- the run limit and the interrupt ----

#[tokio::test(flavor = "multi_thread")]
async fn run_limit_with_task_in_review_finishes_queue_and_parks() {
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    h.sup.hold_queue_for_tests(true);
    to_review(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    to_review(
        &h,
        "t2",
        &[("two.txt", "2\n")],
        &[],
        &[],
        &brief_for(&["two.txt"]),
    )
    .await;
    // The lead's session ends on its limit with t1 in the merge queue and t2 in Review.
    let sup = h.sup.clone();
    let ending = tokio::spawn(async move { sup.end_run(RunEnd::Limit).await });
    h.until_state_within(2, TaskState::Parked, 60).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    h.sup.hold_queue_for_tests(false);
    let r = tokio::time::timeout(Duration::from_secs(120), ending)
        .await
        .expect("end_run did not finish")
        .unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    assert_eq!(r.parked, vec![TaskId(2)]);
    assert!(r.needs_you());
    let j = h.journal();
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::Parked { task: TaskId(2), reason } if reason == "run_limit"
    )));
    // The Final follows `--land in-place`, with no lead call.
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "done.txt").as_deref(), Some("done\n"));
    assert_eq!(user_file(&h, "two.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupt_cancels_running_sidekick_and_journals_it() {
    let h = H::new(Opts::default()).await;
    let dir = h.sleeping_sidekick().await;
    // The first SIGINT: the CLI cancels the lead's token and ends the run.
    h.cancel.cancel();
    let r = end(&h, RunEnd::Interrupted).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    common::assert_gone(&dir).await;
    let j = h.journal();
    assert!(j.iter().any(|e| matches!(
        e,
        JournalEntry::TaskMoved {
            task: TaskId(1),
            to: TaskState::Cancelled,
            ..
        }
    )));
    let reasons: Vec<&str> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::Cancelled {
                task: TaskId(1),
                reason,
            } => Some(reason.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, vec!["interrupted"]);
    // The sidekick's session logged its end.
    let lead: fusor_store::SessionId = h.lead_id().parse().unwrap();
    let kids = h.repo.store.children(&lead).unwrap().ids;
    assert_eq!(kids.len(), 1);
    let log = h.repo.store.read_log(&kids[0]).unwrap();
    assert!(
        log.iter()
            .any(|r| matches!(r.event, fusor_protocol::LogEvent::SessionEnded { .. })),
        "the sidekick session never logged its end"
    );
    assert!(!r.needs_you(), "{r:?}");
    assert!(finals(&j).is_empty());
}

/// The person quits with a sidekick running and chooses Park (Ruling T13): the task is
/// parked as at a limit, with reason `user_quit`, its processes stopped.
#[tokio::test(flavor = "multi_thread")]
async fn quit_parks_live_tasks_with_reason_user_quit() {
    let h = H::new(Opts::default()).await;
    let dir = h.sleeping_sidekick().await;
    let r = end(&h, RunEnd::Quit).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert_eq!(r.parked, vec![TaskId(1)]);
    assert!(r.needs_you());
    common::assert_gone(&dir).await;
    let reasons: Vec<String> = h
        .journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::Parked {
                task: TaskId(1),
                reason,
            } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, vec!["user_quit"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_after_park_cancels_the_tasks_it_parked() {
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    for (task, path) in [("t1", "one.txt"), ("t2", "two.txt")] {
        to_review(&h, task, &[(path, "done\n")], &[], &[], &brief_for(&[path])).await;
    }
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);

    // Park leaves t1 queued. Switch to Cancel once it has parked t2.
    let sup = h.sup.clone();
    let ending = tokio::spawn(async move { sup.end_run(RunEnd::Quit).await });
    h.until_state_within(2, TaskState::Parked, 60).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    h.sup.cancel_tasks().await;
    let report = tokio::time::timeout(END_BOUND, ending)
        .await
        .expect("the queue did not drain")
        .unwrap();
    let j = h.journal();
    assert!(j.iter().any(|e| matches!(
        e, JournalEntry::Parked { task: TaskId(2), reason } if reason == "user_quit"
    )));
    for id in [TaskId(1), TaskId(2)] {
        assert_eq!(h.sup.task_state(id), Some(TaskState::Cancelled));
        assert!(j.iter().any(|e| matches!(
            e, JournalEntry::Cancelled { task, reason } if *task == id && reason == "interrupted"
        )));
    }
    assert!(!report.needs_you(), "{report:?}");
}

// ---- -p sync conflicts (Ruling 86) ----

#[tokio::test(flavor = "multi_thread")]
async fn end_of_run_sync_conflict_is_skipped_and_final_is_tree_moved() {
    let h = p_run(
        Repo::with(&[("a.txt", LINES)]),
        LandMode::InPlace,
        false,
        &["Bash(grep -q one a.txt)"],
    )
    .await;
    merge(
        &h,
        "t1",
        &[("a.txt", &lines_with(1, "one"))],
        &[],
        &["a.txt"],
        &common::brief(&["a.txt"], &["grep -q one a.txt"], false),
    )
    .await;
    // The 10 s bound is on the end of the run only, not the setup and the merge before it.
    tokio::time::timeout(END_BOUND, async {
        let before = tip(&h);
        // The lead edits line 1 too, in place, and ends its turn.
        fs::write(h.repo.user.join("a.txt"), lines_with(1, "ONE")).unwrap();
        assert!(end_turn(&h).await.is_none(), "the lead was woken");
        // Nor later, by the Final's own events: the user settles it (Ruling 86).
        assert!(end_turn(&h).await.is_none(), "the lead was woken later");
        let j = h.journal();
        assert!(j.iter().any(|e| matches!(
            e,
            JournalEntry::SyncSkipped { paths } if *paths == vec![Path::new("a.txt").to_path_buf()]
        )));
        // The final gates ran on the tip, which the skipped sync left as it was.
        assert_eq!(tip(&h), before);
        assert!(j.iter().any(
            |e| matches!(e, JournalEntry::FinalGates { tip: t, passed: true, .. } if *t == before)
        ));
        match state(&h, 1) {
            LandingState::Held(HoldReason::TreeMoved { paths, .. }) => {
                assert_eq!(paths, vec![Path::new("a.txt").to_path_buf()])
            }
            other => panic!("the Final is {other:?}"),
        }
        assert_eq!(user_file(&h, "a.txt").unwrap(), lines_with(1, "ONE"));
        let r = end(&h, RunEnd::Done).await;
        assert_eq!(r.tree_moved, vec![LandingId(1)]);
        assert!(r.needs_you());
    })
    .await
    .expect("the run did not end within the bound");
}

#[tokio::test(flavor = "multi_thread")]
async fn p_sync_conflict_is_skipped_once_and_delegation_proceeds() {
    let h = p_run(
        Repo::with(&[("a.txt", LINES)]),
        LandMode::InPlace,
        false,
        &["Bash(grep -q one a.txt)"],
    )
    .await;
    merge(
        &h,
        "t1",
        &[("a.txt", &lines_with(1, "one"))],
        &[],
        &["a.txt"],
        &common::brief(&["a.txt"], &["grep -q one a.txt"], false),
    )
    .await;
    fs::write(h.repo.user.join("a.txt"), lines_with(1, "ONE")).unwrap();
    tokio::time::timeout(END_BOUND, async {
        let skipped = |h: &H| {
            h.journal()
                .iter()
                .filter(|e| matches!(e, JournalEntry::SyncSkipped { .. }))
                .count()
        };
        let tip0 = tip(&h);
        // t2: the sync is skipped, t2 starts from the tip, and one trusted note names the
        // paths in an envelope.
        h.router
            .sidekick("t2", script(&[("b.txt", "b\n")], &[], &[]));
        let s2 = h.add_step("step of t2").await;
        let out = h.start(&s2, &brief_for(&["b.txt"])).await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content.matches("[fusor: the tree did not sync").count(),
            1
        );
        let (inside, _) = out.content.split_once("</untrusted-data").unwrap();
        assert!(inside.contains("a.txt"), "{}", out.content);
        assert_eq!(skipped(&h), 1);
        let base2 = h
            .journal()
            .iter()
            .find_map(|e| match e {
                JournalEntry::TaskClaimed {
                    task: TaskId(2),
                    envelope,
                    ..
                } => envelope.base_sha.clone(),
                _ => None,
            })
            .unwrap();
        assert_eq!(base2, tip0);
        // t3: the same conflict again adds no note.
        h.router
            .sidekick("t3", script(&[("c.txt", "c\n")], &[], &[]));
        let s3 = h.add_step("step of t3").await;
        let out = h.start(&s3, &brief_for(&["c.txt"])).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(!out.content.contains("did not sync"), "{}", out.content);
        assert!(!out.content.contains("untrusted-data"), "{}", out.content);
        assert_eq!(skipped(&h), 2);
    })
    .await
    .expect("the starts did not return within the bound");
    // The sidekicks and their gates run outside the bound (review M3).
    h.until_state_within(2, TaskState::Review, 90).await;
    h.until_state_within(3, TaskState::Review, 90).await;
    for t in [2, 3] {
        until("the results", || {
            h.journal()
                .iter()
                .any(|e| matches!(e, JournalEntry::TaskResult { task, .. } if *task == TaskId(t)))
        })
        .await;
    }
    tokio::time::timeout(END_BOUND, async {
        // The run ends: the lead leaves t2 and t3 in Review twice, so they park, and the
        // end of the run goes on. Results still queued come first; then the reminder.
        loop {
            let ev = end_turn(&h).await.expect("the reminder");
            if ev.iter().any(|e| e.text.contains("kind=\"waiting\"")) {
                break;
            }
        }
        assert!(end_turn(&h).await.is_none());
        let r = end(&h, RunEnd::Done).await;
        assert_eq!(r.parked, vec![TaskId(2), TaskId(3)]);
        assert_eq!(r.tree_moved, vec![LandingId(1)]);
    })
    .await
    .expect("the run did not end within the bound");
}

// ---- landings come only from the live set's own enqueues ----

#[tokio::test(flavor = "multi_thread")]
async fn a_live_session_takes_no_reconciled_landing_from_outside() {
    // Carried item 6: reconcile records merges only in ended sessions.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let m = h.sup.merged_for_landing()[0].clone();
    let before = h.journal().len();
    assert!(h.sup.landings().enqueue_reconciled(&m).is_err());
    assert_eq!(h.journal().len(), before);
    assert!(h.sup.landings().list().is_empty());
    let settled = h.sup.landings().settle_interrupted().await;
    assert!(matches!(settled.as_slice(), [Err(_)]), "{settled:?}");
}

// ---- fix round 1 ----

#[tokio::test(flavor = "multi_thread")]
async fn held_reports_queued_and_interrupted_landings() {
    // Review m2: a landing still queued, and one interrupted mid-write, both need the user.
    let h = H::new(Opts::default()).await;
    h.sup.landings().set_write_fault_for_tests(Some(
        fusor_supervisor::landing::WriteFault::CrashAtRename("b.txt".into()),
    ));
    merge(
        &h,
        "t1",
        &[("a.txt", "a\n"), ("b.txt", "b\n")],
        &[],
        &[],
        &brief_for(&["a.txt", "b.txt"]),
    )
    .await;
    h.sup.landings().set_write_fault_for_tests(None);
    assert_eq!(state(&h, 1), LandingState::Interrupted);
    // t2's merge is queued behind it, never run.
    to_review(
        &h,
        "t2",
        &[("c.txt", "c\n")],
        &[],
        &[],
        &brief_for(&["c.txt"]),
    )
    .await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t2"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(2, TaskState::Merged, 90).await;
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    assert_eq!(state(&h, 2), LandingState::Queued);
    let r = end(&h, RunEnd::Done).await;
    assert_eq!(r.held, vec![LandingId(1), LandingId(2)]);
    assert!(r.needs_you());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_tip_still_journals_the_refused_final() {
    // Review m4: the Final is refused when the integration branch cannot be read, and the
    // refusal is journalled with the last tip known.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let last = tip(&h);
    h.repo.harness.unpin(h.sup.integration_ref()).unwrap();
    assert!(end_turn(&h).await.is_none());
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::FinalRefused { tip, tasks, .. } if *tip == last && *tasks == vec![TaskId(1)]
    )));
    let r = end(&h, RunEnd::Done).await;
    assert!(r.final_refused.is_some() && r.needs_you(), "{r:?}");
    assert_eq!(user_file(&h, "done.txt"), None);
}

/// [`end_turn`] with room for gate runs that time out on purpose.
async fn slow_end_turn(h: &H) -> Option<Vec<fusor_agent::LeadEvent>> {
    tokio::time::timeout(
        Duration::from_secs(120),
        h.inbox.wait(Pause::EndTurn, &CancellationToken::new()),
    )
    .await
    .expect("the wait did not answer within 120 s")
}

/// A `-p` run whose t1 is accepted by `cmd`, admitted through a human message that quotes
/// it (Ruling 14).
async fn p_with_command(cmd: &str) -> H {
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    h.sup.record_human_message(cmd);
    let mut b = brief_for(&["done.txt"]);
    b.acceptance[0].command = cmd.into();
    b.acceptance[0].timeout_s = 2;
    merge(&h, "t1", &[("done.txt", "done\n")], &[], &[], &b).await;
    h
}

fn final_gates(j: &[JournalEntry]) -> Vec<bool> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::FinalGates { passed, .. } => Some(*passed),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_final_gate_timeout_runs_the_gates_once_more() {
    // Review m9, Ruling 22: a Timeout or Infra verdict runs the final gates once more; a
    // pass then lands.
    let dir = tempfile::tempdir().unwrap();
    let (arm, fired) = (dir.path().join("arm"), dir.path().join("fired"));
    let cmd = format!(
        "if test -e {}; then test -e {} || {{ touch {}; sleep 30; }}; fi",
        arm.display(),
        fired.display(),
        fired.display()
    );
    let h = p_with_command(&cmd).await;
    fs::write(&arm, "").unwrap();
    assert!(slow_end_turn(&h).await.is_none());
    let j = h.journal();
    // The Timeout run, then the one more, which passes.
    assert_eq!(final_gates(&j), vec![false, true], "{j:?}");
    let runs = j
        .iter()
        .filter(|e| matches!(e, JournalEntry::GateRun { task: None, .. }))
        .count();
    assert_eq!(runs, 2);
    assert_eq!(state(&h, 1), LandingState::Landed);
    // Twice: a failure, with nothing landed.
    let dir2 = tempfile::tempdir().unwrap();
    let arm2 = dir2.path().join("arm");
    let cmd = format!("if test -e {}; then sleep 30; fi", arm2.display());
    let h = p_with_command(&cmd).await;
    fs::write(&arm2, "").unwrap();
    // The first failure wakes the lead; the second ends the run.
    let ev = slow_end_turn(&h).await.expect("the lead is woken");
    assert!(ev.iter().any(|e| e.text.contains("kind=\"final_gates\"")));
    assert!(slow_end_turn(&h).await.is_none());
    let j = h.journal();
    // Each pass is a run and its one more: four runs, each journalled.
    assert_eq!(final_gates(&j), vec![false; 4]);
    assert_eq!(
        j.iter()
            .filter(|e| matches!(e, JournalEntry::GateRun { task: None, .. }))
            .count(),
        4
    );
    assert!(finals(&j).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_run_lands_nothing_at_its_end() {
    // Review m10: once the run is interrupted, the end of the run lands nothing.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    h.cancel.cancel();
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        h.inbox.wait(Pause::EndTurn, &CancellationToken::new()),
    )
    .await
    .expect("the wait did not answer");
    let _ = end(&h, RunEnd::Done).await;
    assert!(finals(&h.journal()).is_empty());
    assert_eq!(user_file(&h, "done.txt"), None);
    // An interrupt between the final gates passing and the Final lands nothing either.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    let token = h.cancel.clone();
    h.sup
        .set_after_final_gates_for_tests(Some(Box::new(move || token.cancel())));
    assert!(end_turn(&h).await.is_none());
    let j = h.journal();
    assert!(
        j.iter()
            .any(|e| matches!(e, JournalEntry::FinalGates { passed: true, .. }))
    );
    assert!(finals(&j).is_empty());
    assert_eq!(user_file(&h, "done.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_done_run_with_live_tasks_parks_and_reports_them() {
    // Review m11: `end_run(Done)` with a task still live parks it, as Limit does.
    let h = p_run(Repo::new(), LandMode::InPlace, false, &[]).await;
    merge(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &[],
        &[],
        &brief_for(&["done.txt"]),
    )
    .await;
    to_review(
        &h,
        "t2",
        &[("two.txt", "2\n")],
        &[],
        &[],
        &brief_for(&["two.txt"]),
    )
    .await;
    let r = end(&h, RunEnd::Done).await;
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Parked));
    assert_eq!(r.parked, vec![TaskId(2)]);
    assert!(r.needs_you());
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "two.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attended_done_run_leaves_live_tasks_as_they_are() {
    // Re-review N4: m11's parking is `-p` only; attended, Task 22 decides the exit.
    let h = H::new(Opts::default()).await;
    to_review(
        &h,
        "t1",
        &[("two.txt", "2\n")],
        &[],
        &[],
        &brief_for(&["two.txt"]),
    )
    .await;
    let r = end(&h, RunEnd::Done).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
    assert!(r.parked.is_empty(), "{r:?}");
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::Parked { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_the_queue_sends_back_at_the_limit_is_parked() {
    // PR #54 G3: at the run limit, t2 waits in the merge queue and goes back to Lead decision
    // when its rebase conflicts with t1's merge. It is parked, and the run needs you.
    let h = p_run(
        Repo::with(&[("f.txt", LINES)]),
        LandMode::InPlace,
        false,
        &["Bash(grep -q one f.txt)", "Bash(grep -q uno f.txt)"],
    )
    .await;
    h.sup.hold_queue_for_tests(true);
    for (t, word) in [("t1", "one"), ("t2", "uno")] {
        to_review(
            &h,
            t,
            &[("f.txt", &lines_with(1, word))],
            &[],
            &["f.txt"],
            &common::brief(&["f.txt"], &[&format!("grep -q {word} f.txt")], false),
        )
        .await;
        let out = h
            .tool("TaskReview", json!({"action": "accept", "task": t}))
            .await;
        assert!(!out.is_error, "{}", out.content);
    }
    drain(&h).await;
    let sup = h.sup.clone();
    let ending = tokio::spawn(async move { sup.end_run(RunEnd::Limit).await });
    h.sup.hold_queue_for_tests(false);
    let r = tokio::time::timeout(Duration::from_secs(180), ending)
        .await
        .expect("end_run did not finish")
        .unwrap();
    let j = h.journal();
    assert!(
        j.iter().any(|e| matches!(
            e,
            JournalEntry::TaskMoved {
                task: TaskId(2),
                from: TaskState::MergeQueue,
                ..
            }
        )),
        "{j:?}"
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Parked));
    assert_eq!(r.parked, vec![TaskId(2)]);
    assert!(r.needs_you());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flaky_final_gate_runs_the_gates_once_more() {
    // PR #54 G-b, Ruling 22: Flaky, like Timeout and Infra, runs the final gates once more.
    let dir = tempfile::tempdir().unwrap();
    let (arm, fired) = (dir.path().join("arm"), dir.path().join("fired"));
    // Once armed, the first try fails and the re-run in the same run passes: Flaky; the next
    // run passes outright.
    let cmd = format!(
        "if test -e {a}; then test -e {f} || {{ touch {f}; false; }}; fi",
        a = arm.display(),
        f = fired.display()
    );
    let h = p_with_command(&cmd).await;
    fs::write(&arm, "").unwrap();
    assert!(slow_end_turn(&h).await.is_none());
    let j = h.journal();
    assert_eq!(final_gates(&j), vec![false, true], "{j:?}");
    assert_eq!(state(&h, 1), LandingState::Landed);
    // Flaky every time: one lead round, then the failure, with nothing landed.
    let dir2 = tempfile::tempdir().unwrap();
    let (arm2, t2) = (dir2.path().join("arm"), dir2.path().join("toggle"));
    let cmd = format!(
        "if test -e {a}; then if test -e {t}; then rm {t}; else touch {t}; false; fi; fi",
        a = arm2.display(),
        t = t2.display()
    );
    let h = p_with_command(&cmd).await;
    fs::write(&arm2, "").unwrap();
    let ev = slow_end_turn(&h).await.expect("the lead is woken");
    assert!(ev.iter().any(|e| e.text.contains("kind=\"final_gates\"")));
    assert!(slow_end_turn(&h).await.is_none());
    let j = h.journal();
    assert_eq!(final_gates(&j), vec![false; 4]);
    assert!(finals(&j).is_empty());
    let r = end(&h, RunEnd::Done).await;
    assert!(r.final_gates_failed && r.needs_you(), "{r:?}");
}
