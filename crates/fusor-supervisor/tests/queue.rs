//! The merge queue end to end (Task 17): serial merges in the bare harness repo, the
//! merge-time approval of executable config, merged-tree gates, supersede and "built on",
//! withdrawing an entry, and reconcile's `finish_pending`, with fake providers, a fixture
//! repo and a scripted user.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::sup::*;
use common::{brief, git};
use fusor_agent::approval::{MergeCause, MergeDiff, nobody_can_answer};
use fusor_agent::{Answer, Asker, Pause};
use fusor_protocol::journal::{
    AnswerSource, ApprovalRecord, FileChange, JournalEntry, LandMode, RecordedAnswer,
};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, TaskBrief, TaskId, TaskState};
use fusor_supervisor::IdleHook;
use fusor_supervisor::Limits;
use fusor_supervisor::queue::MergeQueue;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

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

/// Whether `task` moved from `from` to `to` on `event`.
fn moved(j: &[JournalEntry], task: u32, from: TaskState, to: TaskState, event: &str) -> bool {
    moves(j)
        .iter()
        .any(|m| m.0 == TaskId(task) && m.1 == from && m.2 == to && m.3 == event)
}

/// Every `Parked` as `(task, reason)`.
fn parks(j: &[JournalEntry]) -> Vec<(TaskId, String)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Parked { task, reason } => Some((*task, reason.clone())),
            _ => None,
        })
        .collect()
}

/// Every `MergeIntent` and `Merged`, in journal order, as `("intent" | "merged", task)`.
fn merge_records(j: &[JournalEntry]) -> Vec<(&'static str, TaskId)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::MergeIntent { task, .. } => Some(("intent", *task)),
            JournalEntry::Merged { task, .. } => Some(("merged", *task)),
            _ => None,
        })
        .collect()
}

/// The commit `task`'s merge advanced the integration ref to.
fn merged_commit(j: &[JournalEntry], task: u32) -> GitSha {
    j.iter()
        .find_map(|e| match e {
            JournalEntry::Merged { task: t, commit } if *t == TaskId(task) => Some(commit.clone()),
            _ => None,
        })
        .expect("a Merged entry")
}

/// `TaskReview` with `input` plus `action` and `task`.
async fn review(h: &H, action: &str, task: &str, mut input: Value) -> fusor_tools::ToolOutput {
    input["action"] = action.into();
    input["task"] = task.into();
    h.tool("TaskReview", input).await
}

async fn accept(h: &H, task: &str) {
    let out = review(h, "accept", task, json!({})).await;
    assert!(!out.is_error, "{}", out.content);
}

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

async fn until_state(h: &H, task: u32, s: TaskState) {
    h.until_state_within(task, s, 90).await;
}

/// Every event queued for the lead so far, joined, without waiting.
async fn drain(h: &H) -> String {
    h.inbox
        .at_safe_point()
        .await
        .events
        .iter()
        .map(|e| e.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Drains the lead's events until one holds `needle`, within 90 s; returns them all.
async fn until_event(h: &H, needle: &str) -> String {
    let end = std::time::Instant::now() + Duration::from_secs(90);
    let mut acc = String::new();
    loop {
        acc.push_str(&drain(h).await);
        if acc.contains(needle) {
            return acc;
        }
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {needle}: {acc}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A test hook that marks `started` and then waits for `release`, whatever the task's
/// cancel token says.
fn held(started: &Arc<AtomicBool>, release: &Arc<Notify>) -> IdleHook {
    let (s, r) = (started.clone(), release.clone());
    Box::new(move |_| {
        let (s, r) = (s.clone(), r.clone());
        Box::pin(async move {
            s.store(true, Ordering::SeqCst);
            r.notified().await
        })
    })
}

/// Task `task`'s last `MergeIntent` as `(tip_before, commit)`.
fn intent_of(j: &[JournalEntry], task: u32) -> (GitSha, GitSha) {
    j.iter()
        .rev()
        .find_map(|e| match e {
            JournalEntry::MergeIntent {
                task: t,
                tip_before,
                commit,
                ..
            } if *t == TaskId(task) => Some((tip_before.clone(), commit.clone())),
            _ => None,
        })
        .expect("a merge intent")
}

/// How many `Merged` entries the journal holds for `task`.
fn merged_count(j: &[JournalEntry], task: u32) -> usize {
    j.iter()
        .filter(|e| matches!(e, JournalEntry::Merged { task: t, .. } if *t == TaskId(task)))
        .count()
}

/// How many `MergeIntent` entries the journal holds for `task`.
fn intent_count(j: &[JournalEntry], task: u32) -> usize {
    j.iter()
        .filter(|e| matches!(e, JournalEntry::MergeIntent { task: t, .. } if *t == TaskId(task)))
        .count()
}

/// Appends `e` to the lead session's journal, as a crash leaves it.
fn journal_raw(h: &H, e: JournalEntry) {
    h.repo.store.journal_append(h.lead.lock(), &e).unwrap();
}

/// The integration tip.
fn tip(h: &H) -> GitSha {
    h.repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap()
}

/// The content of `path` at `commit`, if any.
fn blob_at(h: &H, commit: &GitSha, path: &str) -> Option<String> {
    h.repo
        .harness
        .ls_tree(commit)
        .unwrap()
        .into_iter()
        .find(|e| e.path == Path::new(path))
        .map(|e| String::from_utf8(h.repo.harness.read_blob(&e.sha).unwrap()).unwrap())
}

/// git in the harness repo.
fn hgit(h: &H, args: &[&str]) -> String {
    let dir = h.repo.harness.path().to_str().unwrap().to_owned();
    let mut all = vec!["--git-dir", dir.as_str()];
    all.extend_from_slice(args);
    git(&h.repo.home, &h.repo.root, &all)
}

/// The merge-time approvals the approver was asked, as their inputs.
fn runtime_asks(h: &H) -> Vec<Value> {
    h.approver
        .asked()
        .into_iter()
        .filter(|r| matches!(r.asker, Asker::Runtime { .. }))
        .map(|r| r.input)
        .collect()
}

/// The keyed approvals journalled, as `(task, answer, source, command)`.
fn keyed_approvals(
    j: &[JournalEntry],
) -> Vec<(Option<TaskId>, RecordedAnswer, AnswerSource, String)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Approval {
                task,
                command,
                answer,
                exec_key: Some(_),
            } => Some((*task, answer.answer.clone(), answer.source, command.clone())),
            _ => None,
        })
        .collect()
}

/// A sidekick script writing each `(path, content)`, then reporting Done. `f.txt`, which
/// [`with_lines`] repos hold already, is read first, as an overwrite needs.
fn writes(
    files: &[(&str, &str)],
) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    let mut s: Vec<_> = files
        .iter()
        .enumerate()
        .flat_map(|(i, (p, c))| {
            let mut turns = Vec::new();
            if *p == "f.txt" {
                turns.push(call(&format!("r{i}"), "Read", json!({"file_path": p})));
            }
            turns.push(call(
                &format!("w{i}"),
                "Write",
                json!({"file_path": p, "content": c}),
            ));
            turns
        })
        .collect();
    s.push(call("r1", "Report", report("done")));
    s
}

/// Starts `task` (`t<n>`) on a new step with `b`, its sidekick writing `files`, and waits
/// until it is in Review. Returns the step.
async fn to_review_with(h: &H, task: &str, files: &[(&str, &str)], b: &TaskBrief) -> String {
    h.router.sidekick(task, writes(files));
    let s = h.add_step(&format!("step of {task}")).await;
    let out = h.start(&s, b).await;
    assert!(!out.is_error, "{}", out.content);
    let n: u32 = task[1..].parse().unwrap();
    until_state(h, n, TaskState::Review).await;
    // The lead accepts what it has read: its result is delivered.
    until(&format!("{task}'s result"), || {
        h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskResult { task: t, .. } if *t == TaskId(n)))
    })
    .await;
    s
}

/// As [`to_review_with`], with a brief over `files` accepted by `acceptance`.
async fn to_review(h: &H, task: &str, files: &[(&str, &str)], acceptance: &str) -> String {
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    to_review_with(h, task, files, &brief(&names, &[acceptance], false)).await
}

/// A file of nine numbered lines, which edits two lines apart merge cleanly in.
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

/// A harness over a repo whose first commit holds `f.txt` with [`LINES`].
async fn with_lines(o: Opts) -> H {
    H::try_new(Repo::with(&[("f.txt", LINES)]), o)
        .await
        .unwrap()
}

// ---- serial merges ----

#[tokio::test(flavor = "multi_thread")]
async fn merges_are_serial_and_fast_forward() {
    // A credential in the parent environment: the merged-tree gates strip it, as task gates
    // do (Ruling 83), or `test -z` fails at the merge.
    let mut env = std::collections::BTreeMap::new();
    env.insert("PGPASSWORD".to_owned(), "hunter2".to_owned());
    let h = H::new(Opts {
        parent_env: env,
        ..Opts::default()
    })
    .await;
    h.sup.hold_queue_for_tests(true);
    to_review(
        &h,
        "t1",
        &[("a.txt", "a\n")],
        "test -z \"$PGPASSWORD\" && test -f a.txt",
    )
    .await;
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    let tip0 = tip(&h);
    accept(&h, "t1").await;
    accept(&h, "t2").await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::MergeQueue));
    h.sup.hold_queue_for_tests(false);
    until_state(&h, 1, TaskState::Merged).await;
    until_state(&h, 2, TaskState::Merged).await;
    let j = h.journal();
    // One at a time, in the order accepted.
    assert_eq!(
        merge_records(&j),
        vec![
            ("intent", TaskId(1)),
            ("merged", TaskId(1)),
            ("intent", TaskId(2)),
            ("merged", TaskId(2)),
        ]
    );
    let (c1, c2) = (merged_commit(&j, 1), merged_commit(&j, 2));
    // Each merge is one commit on the tip before it: the integration ref only moves forward.
    let intents: Vec<(TaskId, GitSha, GitSha)> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::MergeIntent {
                task,
                tip_before,
                commit,
                ..
            } => Some((*task, tip_before.clone(), commit.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(intents[0], (TaskId(1), tip0.clone(), c1.clone()));
    assert_eq!(intents[1], (TaskId(2), c1.clone(), c2.clone()));
    assert_eq!(hgit(&h, &["rev-parse", &format!("{c1}^")]), tip0.as_str());
    assert_eq!(hgit(&h, &["rev-parse", &format!("{c2}^")]), c1.as_str());
    assert_eq!(tip(&h), c2);
    assert_eq!(blob_at(&h, &c2, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(blob_at(&h, &c2, "b.txt").as_deref(), Some("b\n"));
    // The commit is the harness's, with the task and patch ID as trailers.
    let session = h.lead_id();
    let msg = hgit(&h, &["log", "-1", "--format=%an <%ae>%n%B", c1.as_str()]);
    assert!(
        msg.starts_with("Fusor <fusor@localhost>\nfusor: t1 do it\n"),
        "{msg}"
    );
    assert!(
        msg.contains(&format!("\nFusor-Task: {session}/t1\n")),
        "{msg}"
    );
    let pid = j
        .iter()
        .find_map(|e| match e {
            JournalEntry::MergeIntent {
                task: TaskId(1),
                patch_id,
                ..
            } => Some(patch_id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(msg.contains(&format!("Fusor-Patch-Id: {pid}")), "{msg}");
    // t2's merge ran its own command and t1's (Ruling 19) at the tip and at the merge.
    let accepted_at = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::Merged {
                    task: TaskId(1),
                    ..
                }
            )
        })
        .unwrap();
    let t2_runs: Vec<&JournalEntry> = j[accepted_at..]
        .iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::GateRun {
                    task: Some(TaskId(2)),
                    ..
                }
            )
        })
        .collect();
    assert_eq!(t2_runs.len(), 2, "{t2_runs:?}");
    let ev = drain(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"merged\""), "{ev}");
    assert!(ev.contains("task=\"t2\" state=\"merged\""), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_green_tasks_that_break_together_are_caught() {
    let h = H::new(Opts::default()).await;
    let a1 = "test -f a.txt && test ! -f b.txt";
    to_review(&h, "t1", &[("a.txt", "a\n")], a1).await;
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let after_t1 = tip(&h);
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::LeadDecision).await;
    let j = h.journal();
    assert!(
        moved(
            &j,
            2,
            TaskState::MergeQueue,
            TaskState::LeadDecision,
            "MergeGatesFailed"
        ),
        "{:?}",
        moves(&j)
    );
    assert_eq!(tip(&h), after_t1, "nothing merged");
    let ev = drain(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"lead_decision\""), "{ev}");
    // Its logs are labelled gate_log blobs, read through ReadStored.
    let pointers: Vec<&str> = ev
        .split("fusor://blob/")
        .skip(1)
        .map(|r| &r[..64])
        .collect();
    assert!(!pointers.is_empty(), "{ev}");
    for p in pointers {
        let (_, label) = h.stored.get(p).expect("a stored blob");
        assert_eq!(label.as_deref(), Some("gate_log"));
    }
    // An override journals the merge gate run's checks, not the task's own last run, which
    // passed (carried item 3).
    let out = review(
        &h,
        "override_gate",
        "t2",
        json!({"reason": "t1's check is wrong"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let checks = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::GateOverride {
                task: TaskId(2),
                checks,
                ..
            } => Some(checks),
            _ => None,
        })
        .expect("a GateOverride");
    assert_eq!(
        checks.get(a1),
        Some(&fusor_protocol::task::CheckOutcome::Fail),
        "{checks:?}"
    );
    // Back in the queue, the overridden check counts as passing, and the merge carries the
    // override for landing.
    until_state(&h, 2, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    let t2 = landed.iter().find(|m| m.task == TaskId(2)).unwrap();
    assert!(t2.flags.contains(&Flag::GateOverride), "{:?}", t2.flags);
    assert!(t2.holds.contains(&Flag::GateOverride), "{:?}", t2.holds);
}

#[tokio::test(flavor = "multi_thread")]
async fn conflict_goes_to_lead_decision() {
    let h = H::new(Opts::default()).await;
    to_review(&h, "t1", &[("c.txt", "one\n")], "test -f c.txt").await;
    to_review(&h, "t2", &[("c.txt", "two\n")], "test -f c.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let after_t1 = tip(&h);
    drain(&h).await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::LeadDecision).await;
    let j = h.journal();
    assert!(moved(
        &j,
        2,
        TaskState::MergeQueue,
        TaskState::LeadDecision,
        "MergeConflict"
    ));
    assert_eq!(tip(&h), after_t1);
    // The conflicted paths are sidekick text: inside an envelope.
    let ev = drain(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"lead_decision\""), "{ev}");
    let envelope = ev
        .split("<untrusted-data id=\"")
        .nth(1)
        .expect("an envelope");
    assert!(envelope.contains("source=\"paths\""), "{ev}");
    assert!(envelope.contains("c.txt"), "{ev}");
    let header = ev.split("<untrusted-data id=\"").next().unwrap();
    assert!(!header.contains("c.txt"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_patch_id_goes_back_to_review() {
    check_changed_patch(with_lines(Opts::default()).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_patch_returns_to_the_lead_without_another_critic_round() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = with_lines(Opts {
        critic: Some(critic.clone()),
        critic_rounds: 2,
        ..Opts::default()
    })
    .await;
    check_changed_patch(h).await;
    let requests = critic.requests();
    assert_eq!(requests.len(), 2);
    assert!(request_text(&requests[0]).contains("three"));
    assert!(request_text(&requests[1]).contains("five"));
}

async fn check_changed_patch(h: H) {
    let three = LINES.replace("3\n", "three\n");
    let five = LINES.replace("5\n", "five\n");
    to_review(&h, "t1", &[("f.txt", &three)], "grep -q three f.txt").await;
    to_review(&h, "t2", &[("f.txt", &five)], "grep -q five f.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    drain(&h).await;
    // t2 rebases cleanly, but its diff now carries t1's line as context: the lead reviews
    // it again, with a fresh packet.
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Review).await;
    let j = h.journal();
    assert!(moved(
        &j,
        2,
        TaskState::MergeQueue,
        TaskState::Review,
        "PatchChanged"
    ));
    assert!(!merge_records(&j).contains(&("intent", TaskId(2))));
    let ev = until_event(&h, "task=\"t2\" state=\"review\"").await;
    assert!(ev.contains("changed files: 1"), "{ev}");
    // The fresh packet's range is the rebased one: accepted again, it merges.
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Merged).await;
    let f = blob_at(&h, &tip(&h), "f.txt").unwrap();
    assert!(f.contains("three\n") && f.contains("five\n"), "{f}");
}

/// t2 back in Review after a changed patch ID (t1 merged first, and its line is now t2's
/// context), with the fresh packet held at `before_delivery` until the returned notify.
async fn rebased_packet_held(h: &H) -> Arc<Notify> {
    let three = LINES.replace("3\n", "three\n");
    let five = LINES.replace("5\n", "five\n");
    to_review(h, "t1", &[("f.txt", &three)], "grep -q three f.txt").await;
    to_review(h, "t2", &[("f.txt", &five)], "grep -q five f.txt").await;
    accept(h, "t1").await;
    until_state(h, 1, TaskState::Merged).await;
    let (armed, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    let (a, r) = (armed.clone(), release.clone());
    h.sup.set_before_delivery(Box::new(move |_| {
        let (a, r) = (a.clone(), r.clone());
        Box::pin(async move {
            if !a.swap(false, Ordering::SeqCst) {
                return;
            }
            r.notified().await
        })
    }));
    armed.store(true, Ordering::SeqCst);
    accept(h, "t2").await;
    until_state(h, 2, TaskState::Review).await;
    until("the packet to be held", || !armed.load(Ordering::SeqCst)).await;
    release
}

/// How many results t2 has journalled.
fn t2_results(h: &H) -> usize {
    h.journal()
        .iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(2),
                    ..
                }
            )
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn reject_and_answer_wait_for_the_rebased_packet() {
    // While the fresh packet is built, the task is in flight: a reject or an answer would
    // start a driver whose work the late result then overwrites. Once it is delivered they
    // are valid again.
    let h = with_lines(Opts::default()).await;
    let release = rebased_packet_held(&h).await;
    for (action, input) in [
        ("reject", json!({"hints": ["again"]})),
        ("answer", json!({"text": "go on"})),
    ] {
        let out = review(&h, action, "t2", input).await;
        assert!(out.is_error, "{action} during the build: {}", out.content);
    }
    let before = t2_results(&h);
    release.notify_one();
    until("the fresh packet", || t2_results(&h) > before).await;
    let out = review(&h, "reject", "t2", json!({"hints": ["again"]})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(moved(
        &h.journal(),
        2,
        TaskState::Review,
        TaskState::Running,
        "Reject"
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn take_over_waits_for_the_rebased_packet() {
    // Carried since Task 17: while the fresh packet is built the task is in flight, and a
    // take_over would leave the late result to land on a task the lead took over. It is
    // neither offered nor accepted until the packet is delivered.
    let h = with_lines(Opts::default()).await;
    let release = rebased_packet_held(&h).await;
    // An action not valid now names those that are: take_over is not among them.
    let out = review(&h, "keep_superseded", "t2", json!({})).await;
    assert!(
        out.is_error && out.content.contains("valid actions:"),
        "{}",
        out.content
    );
    assert!(!out.content.contains("take_over"), "{}", out.content);
    // Refused by the in-flight guard itself, which runs before the valid-actions check and
    // names why (final-fixes review m2), not only as an action not valid now.
    let out = review(&h, "take_over", "t2", json!({})).await;
    assert!(out.is_error, "take_over during the build: {}", out.content);
    assert!(
        out.content.contains("is not available for t2 yet"),
        "{}",
        out.content
    );
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Review));
    let before = t2_results(&h);
    release.notify_one();
    until("the fresh packet", || t2_results(&h) > before).await;
    let out = review(&h, "take_over", "t2", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Takeover));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_and_restart_work_while_the_rebased_packet_is_built() {
    for restart in [false, true] {
        let h = with_lines(Opts::default()).await;
        let release = rebased_packet_held(&h).await;
        if restart {
            change_policy(&h).await;
        }
        let sup = h.sup.clone();
        let tools = sup.lead_tools();
        let ctx = h.ctx();
        let call = tokio::spawn(async move {
            let (tool, input) = if restart {
                ("TaskReview", json!({"action": "rebrief", "task": "t2"}))
            } else {
                (
                    "Delegate",
                    json!({"action": "cancel", "task": "t2", "reason": "no"}),
                )
            };
            let t = tools.iter().find(|t| t.name() == tool).unwrap();
            t.call(input, &ctx).await
        });
        until_state(&h, 2, TaskState::Cancelled).await;
        release.notify_one();
        let out = tokio::time::timeout(Duration::from_secs(60), call)
            .await
            .expect("the call returned")
            .unwrap();
        assert!(!out.is_error, "{restart}: {}", out.content);
        assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Cancelled));
        assert_eq!(h.sup.merging_for_tests(), None, "{restart}");
        if restart {
            assert!(!h.task_dir(2).exists(), "the restart discarded t2's work");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_waits_for_the_rebased_packet() {
    // Back in Review after a changed patch ID, t2 cannot be accepted until the fresh packet
    // of the rebased change has reached the lead (Ruling 37).
    let h = with_lines(Opts::default()).await;
    let three = LINES.replace("3\n", "three\n");
    let five = LINES.replace("5\n", "five\n");
    to_review(&h, "t1", &[("f.txt", &three)], "grep -q three f.txt").await;
    to_review(&h, "t2", &[("f.txt", &five)], "grep -q five f.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let (armed, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    let (a, r) = (armed.clone(), release.clone());
    h.sup.set_before_delivery(Box::new(move |_| {
        let (a, r) = (a.clone(), r.clone());
        Box::pin(async move {
            if !a.swap(false, Ordering::SeqCst) {
                return;
            }
            r.notified().await
        })
    }));
    armed.store(true, Ordering::SeqCst);
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Review).await;
    until("the packet to be held", || !armed.load(Ordering::SeqCst)).await;
    let out = review(&h, "accept", "t2", json!({})).await;
    assert!(
        out.is_error,
        "accepted before the fresh packet: {}",
        out.content
    );
    // The fresh result is journalled with its delivery, under one lock.
    let results = |h: &H| {
        h.journal()
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    JournalEntry::TaskResult {
                        task: TaskId(2),
                        ..
                    }
                )
            })
            .count()
    };
    let before = results(&h);
    release.notify_one();
    until("the fresh packet", || results(&h) > before).await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Merged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_flaky_retries_once_then_lead_decision() {
    let h = H::new(Opts::default()).await;
    let (mode, flip) = (h.repo.root.join("mode"), h.repo.root.join("flip"));
    // Flaky only once `mode` exists: fails, then passes on the immediate re-run.
    let command = format!(
        "if [ -e {m} ]; then if [ -e {f} ]; then rm {f}; else touch {f}; exit 1; fi; fi; test -f \
         done.txt",
        m = mode.display(),
        f = flip.display()
    );
    to_review(&h, "t1", &[("done.txt", "done\n")], &command).await;
    let before = tip(&h);
    std::fs::write(&mode, "").unwrap();
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    let j = h.journal();
    assert!(moved(
        &j,
        1,
        TaskState::MergeQueue,
        TaskState::MergeQueue,
        "MergeFlaky"
    ));
    assert!(moved(
        &j,
        1,
        TaskState::MergeQueue,
        TaskState::LeadDecision,
        "MergeFlaky"
    ));
    assert_eq!(tip(&h), before);
    assert!(merge_records(&j).is_empty());
}

// ---- supersede ----

#[tokio::test(flavor = "multi_thread")]
async fn superseded_while_in_merge_queue_goes_to_lead_decision() {
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    let s1 = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    accept(&h, "t2").await;
    accept(&h, "t1").await;
    // t1 waits behind t2 when its step is retracted.
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s1, "reason": "wrong"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    h.sup.hold_queue_for_tests(false);
    until_state(&h, 2, TaskState::Merged).await;
    let j = h.journal();
    assert!(!merge_records(&j).iter().any(|r| r.1 == TaskId(1)));
    // Its entry was withdrawn: no merge gate ran for it.
    let accepted = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::TaskMoved {
                    task: TaskId(1),
                    to: TaskState::MergeQueue,
                    ..
                }
            )
        })
        .unwrap();
    assert!(!j[accepted..].iter().any(|e| matches!(
        e,
        JournalEntry::GateRun {
            task: Some(TaskId(1)),
            ..
        }
    )));
    assert!(blob_at(&h, &tip(&h), "a.txt").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn built_on_superseded_step_needs_keep_superseded() {
    let h = H::new(Opts::default()).await;
    let s1 = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    // t2 starts from the tip, which holds t1's merge.
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s1, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let before = tip(&h);
    drain(&h).await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::LeadDecision).await;
    let j = h.journal();
    assert!(moved(
        &j,
        2,
        TaskState::MergeQueue,
        TaskState::LeadDecision,
        "Superseded"
    ));
    assert_eq!(tip(&h), before);
    let ev = drain(&h).await;
    assert!(ev.contains("built_on_superseded"), "{ev}");
    assert!(ev.contains("keep_superseded"), "{ev}");
    let out = review(&h, "keep_superseded", "t2", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 2, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    let t2 = landed.iter().find(|m| m.task == TaskId(2)).unwrap();
    assert!(
        t2.flags.contains(&Flag::BuiltOnSuperseded {
            step: s1.parse().unwrap()
        }),
        "{:?}",
        t2.flags
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn takeover_finished_after_a_supersede_needs_keep_superseded() {
    // Carried item 2: the step is superseded while its task is in Takeover, which keeps its
    // state; the finished takeover reaches the queue without keep_superseded.
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![call("r1", "Report", json!({"claimed_status": "blocked", "findings": [], "open_questions": ["how?"], "notes": "stuck"}))]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until_state(&h, 1, TaskState::LeadDecision).await;
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Takeover));
    std::fs::write(h.task_dir(1).join("work/done.txt"), "done\n").unwrap();
    let before = tip(&h);
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("t1 to leave the queue", || {
        moved(
            &h.journal(),
            1,
            TaskState::MergeQueue,
            TaskState::LeadDecision,
            "Superseded",
        )
    })
    .await;
    assert_eq!(tip(&h), before);
    assert!(merge_records(&h.journal()).is_empty());
    // Its takeover result has reached the lead, so it can be kept.
    until("t1's result", || {
        h.journal().iter().any(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(1),
                    ..
                }
            )
        })
    })
    .await;
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 1, TaskState::Merged).await;
}

// ---- executable config ----

/// An Edit brief writing `build.rs` and `done.txt`, accepted by `test -f done.txt`.
fn build_brief() -> TaskBrief {
    brief(&["build.rs", "done.txt"], &["test -f done.txt"], false)
}

const BUILD: &[(&str, &str)] = &[("build.rs", "fn main() {}\n"), ("done.txt", "done\n")];

/// Two results captured on the same base. The first edits the script and
/// the second only makes it executable.
async fn script_edits(mut opts: Opts) -> H {
    opts.allow.extend([
        "Bash(grep new build.rs)".into(),
        "Bash(chmod +x build.rs)".into(),
        "Bash(test -x build.rs)".into(),
    ]);
    let h = H::try_new(Repo::with(&[("build.rs", "old\n")]), opts)
        .await
        .unwrap();
    h.router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"build.rs"})),
            call(
                "write",
                "Write",
                json!({"file_path":"build.rs", "content":"new\n"}),
            ),
            call("done", "Report", report("done")),
        ],
    );
    h.router.sidekick(
        "t2",
        vec![
            call("mode", "Bash", json!({"command":"chmod +x build.rs"})),
            call("done", "Report", report("done")),
        ],
    );
    for (id, gate) in [(1, "grep new build.rs"), (2, "test -x build.rs")] {
        let step = h.add_step(gate).await;
        let out = h.start(&step, &brief(&["build.rs"], &[gate], false)).await;
        assert!(!out.is_error, "{}", out.content);
        until_state(&h, id, TaskState::Review).await;
        until("reviewed script", || {
            h.journal()
                .iter()
                .any(|e| matches!(e, JournalEntry::TaskResult { task, .. } if *task == TaskId(id)))
        })
        .await;
    }
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn making_a_rebased_script_executable_needs_a_second_yes() {
    let h = script_edits(Opts::default()).await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Merged).await;
    let script = h
        .repo
        .harness
        .ls_tree(&tip(&h))
        .unwrap()
        .into_iter()
        .find(|e| e.path == Path::new("build.rs"))
        .unwrap();
    assert_eq!(script.mode, 0o100755);
    assert_eq!(blob_at(&h, &tip(&h), "build.rs").as_deref(), Some("new\n"));
    let asks: Vec<_> = h
        .approver
        .asked()
        .into_iter()
        .filter(|r| matches!(r.asker, Asker::Runtime { task: TaskId(2) }))
        .collect();
    let shown = |i: usize| &asks[i].details.merge.as_ref().unwrap().files[0];
    assert_eq!(
        shown(0).diff,
        MergeDiff::Text {
            before: "old\n".into(),
            after: "old\n".into()
        }
    );
    assert_eq!(
        asks.len(),
        2,
        "new text became executable after approval of only the old text"
    );
    assert_eq!(
        shown(1).diff,
        MergeDiff::Text {
            before: "old\n".into(),
            after: "new\n".into()
        }
    );
    assert_eq!(
        (shown(1).before_mode, shown(1).after_mode),
        (Some(0o100644), Some(0o100755))
    );
    assert_eq!(t2_results(&h), 1);
    assert!(shown(1).causes.contains(&MergeCause::ChangedAfterApproval));
    assert!(shown(1).causes.contains(&MergeCause::PermissionsOnly {
        approved_text: true
    }));
    assert!(!shown(0).causes.contains(&MergeCause::ChangedAfterApproval));
    assert!(
        !shown(0)
            .causes
            .iter()
            .any(|c| matches!(c, MergeCause::PermissionsOnly { .. }))
    );
    let keys: Vec<_> = h
        .journal()
        .into_iter()
        .filter_map(|entry| match entry {
            JournalEntry::Approval {
                task: Some(TaskId(2)),
                exec_key,
                ..
            } => exec_key,
            _ => None,
        })
        .collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_recheck_shows_current_text_when_the_approved_blob_was_binary() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::with(&[("build.rs", "old\0binary")]);
    let h = H::try_new(repo, Opts::default()).await.unwrap();
    let script = h.task_dir(1).join("work/build.rs");
    h.router.before("t1", 2, move || {
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    to_review_with(&h, "t1", &BUILD[1..], &build_brief()).await;
    change_script(&h);
    accept(&h, "t1").await;
    until("the queue to settle", || {
        h.sup.task_state(TaskId(1)) != Some(TaskState::MergeQueue)
    })
    .await;
    let asks: Vec<_> = h
        .approver
        .asked()
        .into_iter()
        .filter_map(|r| r.details.merge)
        .collect();
    assert_eq!(asks.len(), 2, "{asks:?}");
    assert_eq!(asks[0].files[0].diff, MergeDiff::Binary);
    assert!(
        asks[1].files[0]
            .causes
            .contains(&MergeCause::PermissionsOnly {
                approved_text: false
            })
    );
    assert_eq!(
        asks[1].files[0].diff,
        MergeDiff::Text {
            before: String::new(),
            after: "new\n".into(),
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawing_during_the_second_question_discards_the_answer() {
    let h = script_edits(Opts::default()).await;
    let before = tip(&h);
    let approver = Arc::downgrade(&h.approver);
    let mut first = true;
    *h.approver.on_ask.lock().unwrap() = Some(Box::new(move |_| {
        if !std::mem::take(&mut first) {
            *approver.upgrade().unwrap().hold_next.lock().unwrap() = Some(Arc::new(Notify::new()));
        }
    }));
    accept(&h, "t2").await;
    until("the second question or an unexpected merge", || {
        runtime_asks(&h).len() == 3 || tip(&h) != before
    })
    .await;
    assert_eq!(runtime_asks(&h).len(), 3);
    let out = h
        .tool(
            "Delegate",
            json!({"action":"cancel","task":"t2","reason":"withdraw"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Cancelled));
    assert_eq!(tip(&h), before);
    let journal = h.journal();
    assert_eq!(keyed_approvals(&journal).len(), 2);
    assert_eq!(intent_count(&journal, 2), 0);
}

/// Leave a mode-only edit in the queue so the integration branch can
/// move after the first answer, either live or across a restart.
async fn queued_script(approve_exec_config: bool) -> H {
    use std::os::unix::fs::PermissionsExt;

    let h = H::try_new(
        Repo::with(&[("build.rs", "old\n")]),
        Opts {
            attended: false,
            land: LandMode::InPlace,
            approve_exec_config,
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    h.sup.hold_queue_for_tests(true);
    let script = h.task_dir(1).join("work/build.rs");
    h.router.before("t1", 2, move || {
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    to_review_with(&h, "t1", &BUILD[1..], &build_brief()).await;
    accept(&h, "t1").await;
    h
}

fn script_answer(h: &H, text: &str, answer: RecordedAnswer, source: AnswerSource) -> JournalEntry {
    let sha = h
        .repo
        .harness
        .hash_blob(text.as_bytes())
        .unwrap()
        .to_string();
    let change = FileChange {
        path: "build.rs".into(),
        before: Some((0o100644, sha.clone())),
        after: Some((0o100755, sha)),
    };
    let key = fusor_supervisor::flags::exec_key(&["build.rs".into()], &[change]);
    JournalEntry::Approval {
        task: Some(TaskId(1)),
        command: "build.rs".into(),
        answer: ApprovalRecord { answer, source },
        exec_key: Some(key),
    }
}

fn change_script(h: &H) -> GitSha {
    let old = tip(h);
    let new = harness_commit(h, &old, &[("build.rs", "new\n")]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &new, Some(&old))
        .unwrap();
    new
}

fn assert_up_front_merge(h: &H) {
    let journal = h.journal();
    assert!(runtime_asks(h).is_empty());
    assert!(parks(&journal).is_empty());
    assert_eq!(tip(h), merged_commit(&journal, 1));
    assert_eq!(blob_at(h, &tip(h), "build.rs").as_deref(), Some("new\n"));
    assert_eq!(keyed_approvals(&journal).len(), 2);
    for text in ["old\n", "new\n"] {
        let yes = script_answer(h, text, RecordedAnswer::Yes, AnswerSource::UpFront);
        assert!(
            journal.contains(&yes),
            "missing up-front approval for {text:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn up_front_approval_follows_a_script_changed_after_the_first_answer() {
    let h = queued_script(true).await;
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    h.sup.set_before_advance(held(&started, &release));
    h.sup.hold_queue_for_tests(false);
    until("first merge intent", || started.load(Ordering::SeqCst)).await;
    assert_eq!(keyed_approvals(&h.journal()).len(), 1);
    let new = change_script(&h);
    h.sup.set_before_advance(Box::new(|_| Box::pin(async {})));
    release.notify_one();
    until("the queue to settle", || {
        h.sup.task_state(TaskId(1)) != Some(TaskState::MergeQueue)
    })
    .await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    assert_eq!(intent_of(&h.journal(), 1).0, new);
    assert_up_front_merge(&h);
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_uses_the_original_flag_for_a_script_changed_after_the_first_answer() {
    let h = queued_script(true).await;
    journal_raw(
        &h,
        script_answer(&h, "old\n", RecordedAnswer::Yes, AnswerSource::UpFront),
    );
    let new = change_script(&h);
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].tip_before, new);
    assert_up_front_merge(&h);
}

async fn assert_script_parked(h: &H, expected_tip: GitSha, answers: usize) {
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    assert_eq!(tip(h), expected_tip);
    let journal = h.journal();
    assert_eq!(parks(&journal), [(TaskId(1), "exec_config".into())]);
    assert_eq!(intent_count(&journal, 1), 0);
    assert_eq!(keyed_approvals(&journal).len(), answers);
    assert!(runtime_asks(h).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_without_the_flag_parks_a_script_changed_after_a_persons_yes() {
    let h = queued_script(false).await;
    journal_raw(
        &h,
        script_answer(&h, "old\n", RecordedAnswer::Yes, AnswerSource::User),
    );
    let new = change_script(&h);
    assert_script_parked(&h, new, 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn recovery_honors_a_recorded_refusal_of_the_changed_script_over_the_flag() {
    let h = queued_script(true).await;
    journal_raw(
        &h,
        script_answer(&h, "old\n", RecordedAnswer::Yes, AnswerSource::UpFront),
    );
    let new = change_script(&h);
    journal_raw(
        &h,
        script_answer(
            &h,
            "new\n",
            RecordedAnswer::No { comment: None },
            AnswerSource::User,
        ),
    );
    assert_script_parked(&h, new, 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moving_tip_only_reopens_the_file_that_changed() {
    use std::os::unix::fs::PermissionsExt;
    let h = H::try_new(Repo::with(&[("build.rs", "old\n")]), Opts::default())
        .await
        .unwrap();
    let script = h.task_dir(1).join("work/build.rs");
    h.router.before("t1", 2, move || {
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    to_review(
        &h,
        "t1",
        &[("Makefile", "all:\n"), ("done.txt", "done\n")],
        "test -f done.txt",
    )
    .await;
    // Move the ref between the intent and the conditional update. The next
    // try sees new text. Another move changes only an unrelated file.
    let base = tip(&h);
    let changed = harness_commit(&h, &base, &[("build.rs", "new\n")]);
    let unrelated = harness_commit(&h, &changed, &[("other", "other\n")]);
    let harness = h.repo.harness.clone();
    let branch = h.sup.integration_ref().to_owned();
    let advances =
        std::sync::Mutex::new([(base, changed.clone()), (changed, unrelated.clone())].into_iter());
    h.sup.set_before_advance(Box::new(move |_| {
        if let Some((from, to)) = advances.lock().unwrap().next() {
            harness.update_ref(&branch, &to, Some(&from)).unwrap();
        }
        Box::pin(async {})
    }));
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    assert_eq!(intent_count(&h.journal(), 1), 3);
    assert_eq!(intent_of(&h.journal(), 1).0, unrelated);
    let asks = runtime_asks(&h);
    assert_eq!(asks.len(), 2, "{asks:?}");
    assert_eq!(asks[0]["paths"], json!(["Makefile", "build.rs"]));
    assert_eq!(asks[1]["paths"], json!(["build.rs"]));
    let detail = h
        .approver
        .asked()
        .into_iter()
        .filter_map(|r| r.details.merge)
        .next_back()
        .unwrap();
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].path, "build.rs");
    assert_eq!(detail.other_files, ["Makefile", "done.txt"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rebased_question_follows_a_renamed_script() {
    use fusor_git::merge::{Edit, commit_edits};
    use std::os::unix::fs::PermissionsExt;

    // Patch IDs ignore spaces, even in the name of a file.
    let (old, new) = ("a b/build.rs", "ab/build.rs");
    let h = H::try_new(Repo::with(&[(old, LINES)]), Opts::default())
        .await
        .unwrap();
    let script = h.task_dir(1).join("work").join(old);
    h.router.before("t1", 2, move || {
        std::fs::write(&script, LINES.replace('1', "one")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    let base = tip(&h);
    let edits = [
        Edit {
            path: old.into(),
            entry: None,
        },
        Edit {
            path: new.into(),
            entry: Some((
                0o100644,
                h.repo.harness.hash_blob(LINES.as_bytes()).unwrap(),
            )),
        },
    ];
    let moved = commit_edits(
        &h.repo.harness,
        &base,
        &edits,
        "refs/fusor/test/rename",
        "rename",
    )
    .unwrap();
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &moved, Some(&base))
        .unwrap();
    accept(&h, "t1").await;
    until("merge or review", || {
        h.sup.task_state(TaskId(1)) != Some(TaskState::MergeQueue)
    })
    .await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    let asks = runtime_asks(&h);
    assert_eq!(asks.len(), 2);
    assert_eq!(asks[0]["paths"], json!([old]));
    assert_eq!(asks[1]["paths"], json!([old, new]));
    let detail = h
        .approver
        .asked()
        .into_iter()
        .filter_map(|r| r.details.merge)
        .next_back()
        .unwrap();
    let script = &detail.files[1];
    assert_eq!(script.path, new);
    assert!(
        !script
            .causes
            .iter()
            .any(|c| matches!(c, MergeCause::PermissionsOnly { .. }))
    );
    assert_eq!(script.before_mode, Some(0o100644));
    assert_eq!(script.after_mode, Some(0o100755));
    assert_eq!(
        script.diff,
        MergeDiff::Text {
            before: LINES.into(),
            after: LINES.replace('1', "one")
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_card_uses_only_the_listed_files_from_the_reviewed_commit() {
    let h = H::new(Opts::default()).await;
    let files = [BUILD[0], BUILD[1], ("Makefile", "check:\n\ttrue\n")];
    let mut b = brief(
        &["build.rs", "done.txt", "Makefile"],
        &["test -f done.txt"],
        false,
    );
    b.goal = "  Add  build steps.  \nExtra instructions".into();
    to_review_with(&h, "t1", &files, &b).await;
    // The folder and task checkout now disagree with the captured work.
    std::fs::write(h.repo.user.join("Makefile"), "local\n").unwrap();
    std::fs::write(h.task_dir(1).join("work/build.rs"), "later\n").unwrap();
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let req = h
        .approver
        .asked()
        .into_iter()
        .find(|r| matches!(r.asker, Asker::Runtime { .. }))
        .unwrap();
    assert_eq!(
        req.input,
        json!({"task":"t1","paths":["Makefile","build.rs"]})
    );
    assert_eq!(req.details.home, h.repo.home);
    let detail = req.details.merge.unwrap();
    assert_eq!(detail.title, "Add  build steps.");
    assert_eq!(detail.files.len(), 2);
    assert_eq!(detail.other_files, ["done.txt"]);
    for (shown, (path, body)) in detail.files.iter().zip([files[2], files[0]]) {
        assert_eq!(shown.path, path);
        assert_eq!(
            shown.causes,
            [MergeCause::Protected(ProtectedClass::BuildScripts)]
        );
        assert_eq!(shown.before_mode, None);
        assert_eq!(shown.after_mode, Some(0o100644));
        assert_eq!(
            shown.diff,
            MergeDiff::Text {
                before: String::new(),
                after: body.into()
            }
        );
        assert_eq!(blob_at(&h, &tip(&h), path).as_deref(), Some(body));
    }
    assert_eq!(keyed_approvals(&h.journal())[0].3, "Makefile, build.rs");
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_card_keeps_all_causes_and_lists_even_unshowable_changes() {
    use std::fs;

    let original = "all:\n".repeat(500);
    let repo = Repo::with(&[(".github/Makefile", &original), ("justfile", "old\n")]);
    git(
        &repo.home,
        &repo.user,
        &["config", "core.hooksPath", ".github"],
    );
    let h = H::try_new(
        repo,
        Opts {
            limits: Limits {
                diff_max_bytes: 4096,
                ..Default::default()
            },
            ..Opts::default()
        },
    )
    .await
    .unwrap();
    h.router.sidekick("t1", vec![call("r1", "Report", json!({
        "claimed_status": "blocked", "findings": [], "open_questions": ["how?"], "notes": "stuck"
    }))]);
    let s = h.add_step("change build files").await;
    assert!(!h.start(&s, &build_brief()).await.is_error);
    until_state(&h, 1, TaskState::LeadDecision).await;
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let work = h.task_dir(1).join("work");
    // The patch is small. Its two complete versions together exceed the budget.
    fs::write(work.join(".github/Makefile"), format!("{original}new:\n")).unwrap();
    fs::write(work.join("build.rs"), b"\0\xff").unwrap();
    fs::write(work.join("Makefile"), ["AKIA", "FAKEEXAMPLE00000"].concat()).unwrap();
    fs::remove_file(work.join("justfile")).unwrap();
    fs::write(work.join("done.txt"), "done\n").unwrap();
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 1, TaskState::Merged).await;
    let req = h
        .approver
        .asked()
        .into_iter()
        .find(|r| matches!(r.asker, Asker::Runtime { .. }))
        .unwrap();
    let files = req.details.merge.unwrap().files;
    assert_eq!(
        files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        [".github/Makefile", "Makefile", "build.rs", "justfile"]
    );
    assert_eq!(
        files[0].causes,
        [
            MergeCause::Protected(ProtectedClass::Ci),
            MergeCause::Protected(ProtectedClass::BuildScripts),
            MergeCause::InTreeProgram("core.hookspath".into()),
        ]
    );
    assert_eq!(files[0].diff, MergeDiff::TooLarge);
    assert_eq!(files[1].diff, MergeDiff::Withheld);
    assert_eq!(files[2].diff, MergeDiff::Binary);
    assert_eq!(
        files[3].diff,
        MergeDiff::Text {
            before: "old\n".into(),
            after: String::new()
        }
    );
    assert_eq!(files[3].before_mode, Some(0o100644));
    assert_eq!(files[3].after_mode, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_card_never_reuses_a_preview_after_the_reviewed_change_is_replaced() {
    let h = H::new(Opts::default()).await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    // A parallel change added the same build file. The reviewed patch changes,
    // but the original build flag still requires the second question.
    let old = tip(&h);
    let moved = harness_commit(&h, &old, &BUILD[..1]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &moved, Some(&old))
        .unwrap();
    accept(&h, "t1").await;
    until("second reviewed result", || {
        h.journal()
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    JournalEntry::TaskResult {
                        task: TaskId(1),
                        ..
                    }
                )
            })
            .count()
            == 2
    })
    .await;
    assert_eq!(tip(&h), moved);
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let asks: Vec<_> = h
        .approver
        .asked()
        .into_iter()
        .filter(|r| matches!(r.asker, Asker::Runtime { .. }))
        .map(|r| r.details.merge.unwrap().files)
        .collect();
    assert_eq!(asks.len(), 2);
    assert_eq!(
        asks[0][0].diff,
        MergeDiff::Text {
            before: String::new(),
            after: BUILD[0].1.into()
        }
    );
    assert_eq!(asks[1].len(), 1);
    assert_eq!(asks[1][0].path, "build.rs");
    assert_eq!(asks[1][0].diff, MergeDiff::Unavailable);
    assert_eq!(asks[1][0].before_mode, None);
    assert_eq!(asks[1][0].after_mode, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn executable_config_asks_before_merge() {
    for yes in [true, false] {
        let answer = if yes {
            Answer::Yes
        } else {
            Answer::No { comment: None }
        };
        let h = H::new(Opts {
            approver: Some(Scripted::answering(answer)),
            ..Opts::default()
        })
        .await;
        to_review_with(&h, "t1", BUILD, &build_brief()).await;
        let before = tip(&h);
        accept(&h, "t1").await;
        let to = if yes {
            TaskState::Merged
        } else {
            TaskState::LeadDecision
        };
        until_state(&h, 1, to).await;
        let asks = runtime_asks(&h);
        assert_eq!(asks.len(), 1, "{yes}: {asks:?}");
        assert!(asks[0].to_string().contains("build.rs"), "{asks:?}");
        let j = h.journal();
        let approvals = keyed_approvals(&j);
        assert_eq!(approvals.len(), 1, "{approvals:?}");
        assert_eq!(approvals[0].0, Some(TaskId(1)));
        assert_eq!(approvals[0].2, AnswerSource::User);
        if yes {
            assert_eq!(approvals[0].1, RecordedAnswer::Yes);
            let landed = h.sup.merged_for_landing();
            assert!(
                landed[0].holds.contains(&Flag::ProtectedPath {
                    path: PathBuf::from("build.rs"),
                    class: ProtectedClass::BuildScripts
                }),
                "{:?}",
                landed[0].holds
            );
        } else {
            assert!(matches!(approvals[0].1, RecordedAnswer::No { .. }));
            assert!(moved(
                &j,
                1,
                TaskState::MergeQueue,
                TaskState::LeadDecision,
                "ExecutableConfigRefused"
            ));
            assert_eq!(tip(&h), before);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unattended_executable_config_parks() {
    let h = H::new(Opts {
        attended: false,
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Parked).await;
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "exec_config".into())]);
    assert!(runtime_asks(&h).is_empty());
    assert!(keyed_approvals(&h.journal()).is_empty());
    assert_eq!(tip(&h), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_exec_config_answers_merge_approval_up_front() {
    let h = H::new(Opts {
        attended: false,
        approve_exec_config: true,
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    assert!(h.approver.asked().is_empty());
    let approvals = keyed_approvals(&h.journal());
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    let (task, answer, source, command) = &approvals[0];
    assert_eq!(*task, Some(TaskId(1)));
    assert_eq!(*answer, RecordedAnswer::Yes);
    assert_eq!(*source, AnswerSource::UpFront);
    assert!(command.contains("build.rs"), "{command}");
}

#[tokio::test(flavor = "multi_thread")]
async fn new_exec_paths_ask_again() {
    let h = H::new(Opts::default()).await;
    let one = [BUILD[0], BUILD[1], ("x.txt", "one\n")];
    to_review_with(
        &h,
        "t1",
        &one,
        &brief(
            &["build.rs", "done.txt", "x.txt"],
            &["test -f done.txt"],
            false,
        ),
    )
    .await;
    to_review(&h, "t2", &[("x.txt", "two\n")], "test -f x.txt").await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Merged).await;
    // Attempt 1: approved, then it conflicts with t2.
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    assert_eq!(runtime_asks(&h).len(), 1);
    // The lead takes over and adds CI config: a new path, so the approver is asked again.
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let ci = h.task_dir(1).join("work/.github/workflows");
    std::fs::create_dir_all(&ci).unwrap();
    std::fs::write(ci.join("ci.yml"), "on: push\n").unwrap();
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("a second merge-time ask", || runtime_asks(&h).len() == 2).await;
    let asks = runtime_asks(&h);
    assert!(!asks[0].to_string().contains("ci.yml"), "{asks:?}");
    assert!(asks[1].to_string().contains("ci.yml"), "{asks:?}");
    assert!(asks[1].to_string().contains("build.rs"), "{asks:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_no_refuses_without_asking() {
    let h = H::new(Opts {
        approver: Some(Scripted::answering(Answer::No { comment: None })),
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    assert_eq!(runtime_asks(&h).len(), 1);
    // The same work again (a takeover that changes nothing): the same key, refused at once.
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("a second refusal", || {
        moves(&h.journal())
            .iter()
            .filter(|m| m.0 == TaskId(1) && m.3 == "ExecutableConfigRefused")
            .count()
            == 2
    })
    .await;
    assert_eq!(runtime_asks(&h).len(), 1);
    assert_eq!(keyed_approvals(&h.journal()).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_merge_approval_is_not_a_refusal() {
    let approver = Scripted::yes();
    approver
        .script
        .lock()
        .unwrap()
        .push_back(nobody_can_answer());
    let h = H::new(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    accept(&h, "t1").await;
    until("the first ask", || runtime_asks(&h).len() == 1).await;
    until_event(&h, "nobody could answer").await;
    // Nobody refused: nothing keyed is journalled and the task stays in the queue.
    let j = h.journal();
    assert!(keyed_approvals(&j).is_empty(), "{:?}", keyed_approvals(&j));
    assert!(!moves(&j).iter().any(|m| m.3 == "ExecutableConfigRefused"));
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    // The queue's next run asks again, and a Yes merges it.
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    accept(&h, "t2").await;
    until_state(&h, 1, TaskState::Merged).await;
    until_state(&h, 2, TaskState::Merged).await;
    assert_eq!(runtime_asks(&h).len(), 2);
    let approvals = keyed_approvals(&h.journal());
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].1, RecordedAnswer::Yes);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lone_unavailable_entry_asks_again_at_the_leads_next_call() {
    // Attended, with no other entry to come: the lead's wait still returns, and the lead's
    // next tool call asks again rather than leave the entry in the queue for good.
    let approver = Scripted::yes();
    approver
        .script
        .lock()
        .unwrap()
        .push_back(nobody_can_answer());
    let h = H::new(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    drain(&h).await;
    accept(&h, "t1").await;
    let first = h
        .next_events()
        .await
        .expect("the deferral reaches the lead");
    let text: String = first.iter().map(|e| e.text.clone()).collect();
    assert!(text.contains("nobody could answer"), "{text}");
    assert_eq!(runtime_asks(&h).len(), 1);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    // The lead ends its turn again: the wait returns, it does not wait for the entry.
    assert!(h.next_events().await.is_none());
    assert!(
        !moves(&h.journal())
            .iter()
            .any(|m| m.3 == "ExecutableConfigRefused")
    );
    // The lead's next tool call asks again, and the Yes merges it.
    h.inbox.before_call().await;
    until_state(&h, 1, TaskState::Merged).await;
    assert_eq!(runtime_asks(&h).len(), 2);
    let approvals = keyed_approvals(&h.journal());
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].1, RecordedAnswer::Yes);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deferral_is_told_once_per_key() {
    // An approver that can never answer: each of the lead's calls asks again, but only the
    // first deferral of a key reaches the lead, so nothing wakes it again and again.
    let approver = Scripted::yes();
    for _ in 0..4 {
        approver
            .script
            .lock()
            .unwrap()
            .push_back(nobody_can_answer());
    }
    let h = H::new(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    to_review_with(&h, "t1", BUILD, &build_brief()).await;
    drain(&h).await;
    accept(&h, "t1").await;
    let first = h
        .next_events()
        .await
        .expect("the deferral reaches the lead");
    let text: String = first.iter().map(|e| e.text.clone()).collect();
    assert!(text.contains("nobody could answer"), "{text}");
    for n in 2..=4 {
        h.inbox.before_call().await;
        until(&format!("ask {n}"), || {
            runtime_asks(&h).len() == n && h.sup.merging_for_tests().is_none()
        })
        .await;
    }
    assert!(!drain(&h).await.contains("nobody could answer"));
    assert!(h.next_events().await.is_none());
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_answer_after_the_task_left_the_queue_is_dropped() {
    // The step is superseded while its merge-time ask is open: the task is in Lead
    // decision when nobody turns out to be able to answer, so it is not deferred and the
    // lead is not told it stays in the queue.
    let asked = Arc::new(AtomicBool::new(false));
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let go_rx = std::sync::Mutex::new(go_rx);
    let approver = Scripted::yes();
    approver
        .script
        .lock()
        .unwrap()
        .push_back(nobody_can_answer());
    let a = asked.clone();
    *approver.on_ask.lock().unwrap() = Some(Box::new(move |_| {
        a.store(true, Ordering::SeqCst);
        let _ = go_rx.lock().unwrap().recv();
    }));
    let h = H::new(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    let s = to_review_with(&h, "t1", BUILD, &build_brief()).await;
    accept(&h, "t1").await;
    until("the merge-time ask", || asked.load(Ordering::SeqCst)).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    drain(&h).await;
    go_tx.send(()).unwrap();
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    assert!(!drain(&h).await.contains("nobody could answer"));
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_merge_run_never_writes_over_a_new_entry() {
    // t1's merge-time ask is open when its step is superseded, and the lead takes it over
    // and finishes new work, which puts t1 back in the queue as a new entry. Then the tip
    // moves, so the old change's patch ID changes when rebased. The old run's late Yes must
    // not send the old change back for review over the new one: only the new entry
    // decides t1.
    let asked = Arc::new(AtomicBool::new(false));
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let go_rx = std::sync::Mutex::new(go_rx);
    let approver = Scripted::yes();
    let a = asked.clone();
    *approver.on_ask.lock().unwrap() = Some(Box::new(move |_| {
        // Only the first ask waits.
        if !a.swap(true, Ordering::SeqCst) {
            let _ = go_rx.lock().unwrap().recv();
        }
    }));
    let h = with_lines(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    let five = LINES.replace("5\n", "five\n");
    let files = [
        ("build.rs", "fn main() {}\n"),
        ("done.txt", "done\n"),
        ("f.txt", five.as_str()),
    ];
    let s = to_review_with(
        &h,
        "t1",
        &files,
        &brief(
            &["build.rs", "done.txt", "f.txt"],
            &["test -f done.txt"],
            false,
        ),
    )
    .await;
    accept(&h, "t1").await;
    until("the merge-time ask", || asked.load(Ordering::SeqCst)).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let newer = "fn main() { new() }\n";
    std::fs::write(h.task_dir(1).join("work/build.rs"), newer).unwrap();
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 1, TaskState::MergeQueue).await;
    let results = |h: &H| {
        h.journal()
            .into_iter()
            .filter_map(|e| match e {
                JournalEntry::TaskResult {
                    task: TaskId(1),
                    result,
                } => Some(result),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    until("the takeover's result", || results(&h).len() >= 2).await;
    let taken = results(&h).len();
    // Work merged meanwhile changes line 3, which both changes carry as context.
    let old = tip(&h);
    let three = LINES.replace("3\n", "three\n");
    let moved_tip = harness_commit(&h, &old, &[("f.txt", &three)]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &moved_tip, Some(&old))
        .unwrap();
    // The old ask is answered now.
    go_tx.send(()).unwrap();
    until("t1 back in review", || {
        h.sup.merging_for_tests().is_none()
            && h.sup.task_state(TaskId(1)) == Some(TaskState::Review)
            && results(&h).len() > taken
    })
    .await;
    let r = results(&h).pop().unwrap();
    let head = r.head_sha.expect("a head");
    assert_eq!(blob_at(&h, &head, "build.rs").as_deref(), Some(newer));
    assert_eq!(tip(&h), moved_tip);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_entry_frees_the_queue_at_once() {
    // t1's merge-time ask stays open for good. Its step is superseded, and the lead takes it
    // over and finishes: the withdrawal cancels the old run's ask, so the new entry runs
    // (and merges once kept) while that ask is still unanswered.
    let approver = Scripted::yes();
    let held = Arc::new(Notify::new());
    *approver.hold_next.lock().unwrap() = Some(held.clone());
    let h = H::new(Opts {
        approver: Some(approver),
        ..Opts::default()
    })
    .await;
    let s = to_review_with(&h, "t1", BUILD, &build_brief()).await;
    accept(&h, "t1").await;
    until("the merge-time ask", || runtime_asks(&h).len() == 1).await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let newer = "fn main() { new() }\n";
    std::fs::write(h.task_dir(1).join("work/build.rs"), newer).unwrap();
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    // The new entry runs: its own step is superseded, so it waits for the lead (the first
    // Superseded is the withdrawal of the old entry).
    until("the new entry to leave the queue", || {
        moves(&h.journal())
            .iter()
            .filter(|m| m.0 == TaskId(1) && m.3 == "Superseded")
            .count()
            == 2
    })
    .await;
    until("t1's takeover result", || {
        h.journal()
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    JournalEntry::TaskResult {
                        task: TaskId(1),
                        ..
                    }
                )
            })
            .count()
            >= 2
    })
    .await;
    let out = review(&h, "keep_superseded", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 1, TaskState::Merged).await;
    assert_eq!(blob_at(&h, &tip(&h), "build.rs").as_deref(), Some(newer));
    // The first ask was never answered, and nothing came of it.
    assert_eq!(runtime_asks(&h).len(), 2);
    assert!(!drain(&h).await.contains("nobody could answer"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_entry_kills_its_gate_run() {
    // A merge's gate run, slow at the tip, is killed and reaped as soon as its entry is
    // withdrawn by a supersede (no cancel of the task), and the queue is free at once.
    let h = H::new(Opts::default()).await;
    let s = review_with_slow_merge(&h).await;
    accept(&h, "t1").await;
    let gates = h.task_dir(1).parent().unwrap().join(".gates");
    common::wait_for_sleep(&gates).await;
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        h.tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        ),
    )
    .await
    .expect("supersede did not stop the merge");
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    until("the merge to stop", || h.sup.merging_for_tests().is_none()).await;
    common::assert_gone(&gates).await;
    assert!(merge_records(&h.journal()).is_empty());
}

// ---- flags at merge time ----

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_error_at_merge_fails_closed() {
    let h = H::new(Opts::default()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    let before = tip(&h);
    h.sup.set_flags_fault(Some("test: no flags".into()));
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    assert_eq!(tip(&h), before);
    let j = h.journal();
    assert!(merge_records(&j).is_empty());
    assert!(moved(
        &j,
        1,
        TaskState::MergeQueue,
        TaskState::LeadDecision,
        "MergeFlaky"
    ));
    let ev = drain(&h).await;
    assert!(ev.contains("flags could not be computed"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_error_on_the_merged_change_fails_closed() {
    // Step 0's flags are fine; only those over the merged change fail.
    let h = H::new(Opts::default()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    let before = tip(&h);
    h.sup
        .set_merge_flags_fault(Some("test: no merged flags".into()));
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    assert_eq!(tip(&h), before);
    assert!(merge_records(&h.journal()).is_empty());
    let ev = drain(&h).await;
    assert!(
        ev.contains("merged change's flags could not be computed"),
        "{ev}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_override_covers_a_check_that_cannot_run_at_the_tip() {
    // t1's check kills itself (Infra) once `broken` exists, at the tip as at the merge.
    // MergeFlaky twice sends t1 to the lead; the override records that check and lets the
    // baseline run past it, so the merge goes through.
    let h = H::new(Opts::default()).await;
    let broken = h.repo.root.join("broken");
    let cmd = format!(
        "if [ -e {} ]; then kill -9 $$; fi; test -f a.txt",
        broken.display()
    );
    to_review(&h, "t1", &[("a.txt", "a\n")], &cmd).await;
    std::fs::write(&broken, "").unwrap();
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    assert!(moved(
        &h.journal(),
        1,
        TaskState::MergeQueue,
        TaskState::LeadDecision,
        "MergeFlaky"
    ));
    let out = review(
        &h,
        "override_gate",
        "t1",
        json!({"reason": "the check cannot run here"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let checks = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::GateOverride {
                task: TaskId(1),
                checks,
                ..
            } => Some(checks),
            _ => None,
        })
        .expect("a GateOverride");
    assert_eq!(
        checks.get(&cmd),
        Some(&fusor_protocol::task::CheckOutcome::Infra),
        "{checks:?}"
    );
    until_state(&h, 1, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    assert!(
        landed[0].flags.contains(&Flag::GateOverride),
        "{:?}",
        landed[0].flags
    );
}

/// t1 with two acceptance commands: `a`, which kills itself (Infra) once `broken` exists,
/// and `b`, which fails once the tip holds z.txt. Both pass in t1's own gates; then
/// `broken` is made and z.txt is merged meanwhile.
async fn infra_and_a_new_failure(h: &H) -> (String, String) {
    let broken = h.repo.root.join("broken");
    let a = format!("if [ -e {} ]; then kill -9 $$; fi; true", broken.display());
    let b = "test -f a.txt && test ! -f z.txt".to_owned();
    to_review_with(
        h,
        "t1",
        &[("a.txt", "a\n")],
        &brief(&["a.txt"], &[a.as_str(), b.as_str()], false),
    )
    .await;
    std::fs::write(&broken, "").unwrap();
    let old = tip(h);
    let new = harness_commit(h, &old, &[("z.txt", "z\n")]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &new, Some(&old))
        .unwrap();
    (a, b)
}

/// The checks of t1's journalled `GateOverride`.
fn override_checks(h: &H) -> BTreeMap<String, fusor_protocol::task::CheckOutcome> {
    h.journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::GateOverride {
                task: TaskId(1),
                checks,
                ..
            } => Some(checks),
            _ => None,
        })
        .expect("a GateOverride")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_override_of_a_check_that_cannot_run_never_covers_the_others() {
    // At the tip `a` cannot run (Infra) and `b` fails, as an acceptance command does before
    // the work is there. The override names only `a`: `b`'s new failure on the merged tree
    // is still MergeGatesFailed.
    let h = H::new(Opts::default()).await;
    let (a, b) = infra_and_a_new_failure(&h).await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    let out = review(
        &h,
        "override_gate",
        "t1",
        json!({"reason": "the check cannot run here"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let checks = override_checks(&h);
    assert_eq!(
        checks.keys().cloned().collect::<Vec<_>>(),
        vec![a.clone()],
        "{checks:?}"
    );
    until("t1's merge gates to fail", || {
        moved(
            &h.journal(),
            1,
            TaskState::MergeQueue,
            TaskState::LeadDecision,
            "MergeGatesFailed",
        )
    })
    .await;
    assert_eq!(tip(&h), before);
    assert!(!checks.contains_key(&b));
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_never_lets_an_infra_override_cover_a_new_failure() {
    let h = H::new(Opts::default()).await;
    let (a, _) = infra_and_a_new_failure(&h).await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    h.sup.hold_queue_for_tests(true);
    let out = review(
        &h,
        "override_gate",
        "t1",
        json!({"reason": "the check cannot run here"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        override_checks(&h).keys().cloned().collect::<Vec<_>>(),
        vec![a]
    );
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    assert_eq!(
        parks(&h.journal()),
        vec![(TaskId(1), "merge_gates_failed".into())]
    );
    assert_eq!(tip(&h), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_ref_lock_is_flaky_at_once() {
    // An advance that fails while the ref has not moved (a stale `.lock`) is no race: it is
    // MergeFlaky at once, not five more rebases, gate runs and intents.
    let h = H::new(Opts::default()).await;
    let lock_file = h
        .repo
        .harness
        .path()
        .join(format!("{}.lock", h.sup.integration_ref()));
    let l = lock_file.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let l = l.clone();
        Box::pin(async move {
            std::fs::create_dir_all(l.parent().unwrap()).unwrap();
            std::fs::write(&l, "").unwrap();
        })
    }));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    // One try, and the once-more of MergeFlaky.
    assert_eq!(intent_count(&h.journal(), 1), 2);
    assert_eq!(tip(&h), before);
    let _ = std::fs::remove_file(&lock_file);
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_flags_read_attributes_at_the_merge() {
    // Work merged meanwhile puts a filter on *.dat (a capture keeps an uncommitted filtering
    // .gitattributes out, so it arrives here as merged work). t1's a.dat was not filtered at
    // its own base, but is in the merged tree: its merge carries `Filtered`, which holds.
    let h = H::new(Opts::default()).await;
    to_review(&h, "t1", &[("a.dat", "data\n")], "test -f a.dat").await;
    let own_flags = h
        .journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::TaskResult {
                task: TaskId(1),
                result,
            } => Some(result.flags),
            _ => None,
        })
        .next_back()
        .unwrap();
    assert!(
        !own_flags.iter().any(|f| matches!(f, Flag::Filtered { .. })),
        "{own_flags:?}"
    );
    let old = tip(&h);
    let new = harness_commit(&h, &old, &[(".gitattributes", "*.dat filter=x\n")]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &new, Some(&old))
        .unwrap();
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    let m = landed.iter().find(|m| m.task == TaskId(1)).unwrap();
    let filtered = Flag::Filtered {
        path: PathBuf::from("a.dat"),
        attr: "filter=x".into(),
    };
    assert!(m.flags.contains(&filtered), "{:?}", m.flags);
    assert!(m.holds.contains(&filtered), "{:?}", m.holds);
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_moves_are_not_judged_by_a_drivers_generation() {
    // The queue runs outside every driver's scope: a task's driver generation, bumped by a
    // decision, never makes the queue's moves stale (review N1, carried item 10).
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    accept(&h, "t1").await;
    h.sup.bump_generation(TaskId(1));
    h.sup.hold_queue_for_tests(false);
    until_state(&h, 1, TaskState::Merged).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn takeover_without_gate_merges_flagged_ungated() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![call("r1", "Report", json!({"claimed_status": "blocked", "findings": [], "open_questions": ["how?"], "notes": "stuck"}))]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until_state(&h, 1, TaskState::LeadDecision).await;
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    std::fs::write(h.task_dir(1).join("work/done.txt"), "done\n").unwrap();
    // Stand-in for a brief with no gate to run: admission requires one for an Edit.
    h.sup.clear_acceptance_for_tests(TaskId(1));
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until_state(&h, 1, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    assert_eq!(landed.len(), 1);
    assert!(
        landed[0].flags.contains(&Flag::SelfReviewed),
        "{:?}",
        landed[0].flags
    );
    assert!(
        landed[0].flags.contains(&Flag::Ungated),
        "{:?}",
        landed[0].flags
    );
    assert_eq!(blob_at(&h, &tip(&h), "done.txt").as_deref(), Some("done\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn takeover_flags_are_the_tasks_before_the_queue_takes_it() {
    // The queue may take a finished takeover the moment it moves into Merge queue, before
    // the takeover's result is handed back: the merge is judged on the takeover's flags.
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![call("r1", "Report", json!({"claimed_status": "blocked", "findings": [], "open_questions": ["how?"], "notes": "stuck"}))]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until_state(&h, 1, TaskState::LeadDecision).await;
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    std::fs::write(h.task_dir(1).join("work/done.txt"), "done\n").unwrap();
    h.sup.clear_acceptance_for_tests(TaskId(1));
    // The result waits until the merge has read its entry (its intent is journalled).
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_takeover_result(held(&started, &release));
    let out = review(&h, "finish_takeover", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("t1's merge intent", || {
        merge_records(&h.journal()).contains(&("intent", TaskId(1)))
    })
    .await;
    assert!(started.load(Ordering::SeqCst));
    release.notify_one();
    until_state(&h, 1, TaskState::Merged).await;
    let landed = h.sup.merged_for_landing();
    assert_eq!(landed.len(), 1);
    for f in [Flag::SelfReviewed, Flag::Ungated] {
        assert!(landed[0].flags.contains(&f), "{f:?}: {:?}", landed[0].flags);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn merged_task_dir_is_deleted_and_unpinned() {
    let h = H::new(Opts::default()).await;
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    let pin = format!("refs/fusor/base/{}/t1", h.lead_id());
    assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
    assert!(h.task_dir(1).is_dir());
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    // The directory goes first, then the pin (a borrower goes before its pin, Spike 17).
    until("t1's directory and pin to go", || {
        !h.task_dir(1).exists() && h.repo.harness.resolve(&pin).unwrap().is_none()
    })
    .await;
    // The merge is handed to landing.
    let landed = h.sup.merged_for_landing();
    assert_eq!(landed.len(), 1);
    assert_eq!(landed[0].commit, tip(&h));
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_message_is_one_line_of_goal() {
    let h = H::new(Opts::default()).await;
    let mut b = brief(&["done.txt"], &["test -f done.txt"], false);
    b.goal = "fix it\n\nFusor-Task: evil/t9\rSigned-off-by: x\u{2028}y".into();
    to_review_with(&h, "t1", &[("done.txt", "done\n")], &b).await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    let c = merged_commit(&h.journal(), 1);
    let subject = hgit(&h, &["log", "-1", "--format=%s", c.as_str()]);
    assert!(
        subject.starts_with("fusor: t1 fix it Fusor-Task: evil/t9"),
        "{subject}"
    );
    let trailers = hgit(
        &h,
        &[
            "log",
            "-1",
            "--format=%(trailers:key=Fusor-Task,valueonly)",
            c.as_str(),
        ],
    );
    assert_eq!(trailers.trim(), format!("{}/t1", h.lead_id()));
    let signed = hgit(
        &h,
        &[
            "log",
            "-1",
            "--format=%(trailers:key=Signed-off-by)",
            c.as_str(),
        ],
    );
    assert!(signed.trim().is_empty(), "{signed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_waits_for_the_delivered_result() {
    // The queue computes a merge's flags over the result's own: a result still on its way
    // to the lead cannot be accepted.
    let h = H::new(Opts::default()).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let r = release.clone();
    h.sup.set_before_delivery(Box::new(move |_| {
        let r = r.clone();
        Box::pin(async move { r.notified().await })
    }));
    h.router.sidekick("t1", writes(&[("done.txt", "done\n")]));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until_state(&h, 1, TaskState::Review).await;
    let out = review(&h, "accept", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    release.notify_one();
    until("t1's result", || {
        h.journal().iter().any(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(1),
                    ..
                }
            )
        })
    })
    .await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
}

// ---- withdrawing an entry ----

#[tokio::test(flavor = "multi_thread")]
async fn cancel_withdraws_a_queued_entry() {
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    let out = h
        .tool(
            "Delegate",
            json!({"action": "cancel", "task": "t1", "reason": "no"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    h.sup.hold_queue_for_tests(false);
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::Merged).await;
    let j = h.journal();
    assert_eq!(
        merge_records(&j),
        vec![("intent", TaskId(2)), ("merged", TaskId(2))]
    );
    // The cancelled task keeps its directory.
    assert!(h.task_dir(1).is_dir());
}

/// Arm the slow gate only after review. Both the sleep and its command timeout
/// must outlast the test's waits, so a natural exit cannot stand in for a kill.
async fn review_with_slow_merge(h: &H) -> String {
    let slow = h.repo.root.join("slow");
    let command = format!(
        "if [ -e {} ]; then sleep 300; fi; test -f a.txt",
        slow.display()
    );
    let mut b = brief(&["a.txt"], &[&command], false);
    b.acceptance[0].timeout_s = 300;
    let step = to_review_with(h, "t1", &[("a.txt", "a\n")], &b).await;
    std::fs::write(&slow, "").unwrap();
    step
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_aborts_a_merge_in_progress() {
    let h = H::new(Opts::default()).await;
    review_with_slow_merge(&h).await;
    let before = tip(&h);
    accept(&h, "t1").await;
    let gates = h.task_dir(1).parent().unwrap().join(".gates");
    common::wait_for_sleep(&gates).await;
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        h.tool(
            "Delegate",
            json!({"action": "cancel", "task": "t1", "reason": "no"}),
        ),
    )
    .await
    .expect("cancel did not stop the merge");
    assert!(!out.is_error, "{}", out.content);
    // The gate run was killed by its mark, and the merge stopped before the cancel returned.
    assert_eq!(h.sup.merging_for_tests(), None);
    common::assert_gone(&gates).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(merge_records(&h.journal()).is_empty());
    assert_eq!(tip(&h), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_waits_for_a_merge_past_its_intent() {
    let h = H::new(Opts::default()).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let r = release.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let r = r.clone();
        Box::pin(async move { r.notified().await })
    }));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || {
        merge_records(&h.journal()).contains(&("intent", TaskId(1)))
    })
    .await;
    let sup = h.sup.clone();
    let tools = sup.lead_tools();
    let ctx = h.ctx();
    let cancel = tokio::spawn(async move {
        let t = tools.iter().find(|t| t.name() == "Delegate").unwrap();
        t.call(
            json!({"action": "cancel", "task": "t1", "reason": "no"}),
            &ctx,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !cancel.is_finished(),
        "the cancel did not wait for the merge"
    );
    release.notify_one();
    let out = cancel.await.unwrap();
    // The merge finished first: the task is Merged, and the cancel says so.
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("merged"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_before_the_intent_stops_the_merge() {
    // Cancelled after its gates passed and before its intent: the merge sees it and stops.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_intent(held(&started, &release));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until("t1's gates to pass", || started.load(Ordering::SeqCst)).await;
    let sup = h.sup.clone();
    let tools = sup.lead_tools();
    let ctx = h.ctx();
    let cancel = tokio::spawn(async move {
        let t = tools.iter().find(|t| t.name() == "Delegate").unwrap();
        t.call(
            json!({"action": "cancel", "task": "t1", "reason": "no"}),
            &ctx,
        )
        .await
    });
    until_state(&h, 1, TaskState::Cancelled).await;
    release.notify_one();
    let out = cancel.await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(!merge_records(&h.journal()).contains(&("intent", TaskId(1))));
    assert_eq!(tip(&h), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_leaves_a_merge_past_its_intent() {
    // A policy rebuild that cannot build t1's sidekick policy does not cancel t1: it has no
    // sidekick session, and its merge is past its intent.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    h.sup.set_worker_policy_fault(Some(TaskId(1)));
    change_policy(&h).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    release.notify_one();
    until_state(&h, 1, TaskState::Merged).await;
    assert_eq!(h.sup.merged_for_landing().len(), 1);
    assert!(!moves(&h.journal()).iter().any(|m| m.3 == "Cancel"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_leaves_a_queued_entry() {
    // Accepted and waiting in the queue, t1 runs no sidekick: a rebuild that cannot build
    // its sidekick policy leaves it to merge.
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    h.sup.set_worker_policy_fault(Some(TaskId(1)));
    change_policy(&h).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    h.sup.hold_queue_for_tests(false);
    until_state(&h, 1, TaskState::Merged).await;
    assert!(!moves(&h.journal()).iter().any(|m| m.3 == "Cancel"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_move_to_merged_neither_lands_nor_retires() {
    // Past its intent the task must still be in Merge queue when it merges. If something
    // moved it anyway, the merge is journalled as the breach it is: not handed to landing,
    // and its directory and pin are kept.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    h.sup.cancel_unchecked_for_tests(TaskId(1));
    release.notify_one();
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    assert!(h.sup.merged_for_landing().is_empty());
    assert!(h.task_dir(1).is_dir());
    let pin = format!("refs/fusor/base/{}/t1", h.lead_id());
    assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Reconciled { report } if report.contains("could not move to Merged")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supersede_past_the_intent_lets_the_merge_finish() {
    // Once `MergeIntent` is journalled the merge finishes: a supersede then leaves the task
    // in the queue rather than send a merging task to Lead decision.
    let h = H::new(Opts::default()).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let r = release.clone();
    h.sup.set_before_advance(Box::new(move |_| {
        let r = r.clone();
        Box::pin(async move { r.notified().await })
    }));
    let s = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || {
        merge_records(&h.journal()).contains(&("intent", TaskId(1)))
    })
    .await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    release.notify_one();
    until_state(&h, 1, TaskState::Merged).await;
    assert!(!moves(&h.journal()).iter().any(|m| m.3 == "Superseded"));
}

/// Changes the policy file `~/.fusor/settings.json`, which the hashes cover, and has the
/// lead's next safe point rebuild the policy (to the same rules).
async fn change_policy(h: &H) {
    let path = h.repo.fusor.join("settings.json");
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{{\"n\": {}}}", fastrand_n())).unwrap();
    std::fs::rename(&tmp, &path).unwrap();
    h.inbox.at_safe_point().await;
}

fn fastrand_n() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_from_the_merge_queue_withdraws_then_discards() {
    for in_progress in [false, true] {
        let h = H::new(Opts::default()).await;
        if !in_progress {
            h.sup.hold_queue_for_tests(true);
        }
        review_with_slow_merge(&h).await;
        let before = tip(&h);
        accept(&h, "t1").await;
        if in_progress {
            let gates = h.task_dir(1).parent().unwrap().join(".gates");
            common::wait_for_sleep(&gates).await;
        }
        change_policy(&h).await;
        // t2, the restart, has no script: its sidekick fails and never reaches the gates.
        let session = h.lead_id();
        let captures = format!("refs/fusor/capture/{session}/t1");
        assert!(!h.repo.harness.for_each_ref(&captures).unwrap().is_empty());
        let out = review(&h, "rebrief", "t1", json!({})).await;
        assert!(!out.is_error, "{in_progress}: {}", out.content);
        assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
        // No merge of t1 is running once its refs and pin are gone.
        assert_eq!(h.sup.merging_for_tests(), None, "{in_progress}");
        assert!(!h.task_dir(1).exists(), "{in_progress}");
        let pin = format!("refs/fusor/base/{session}/t1");
        assert!(h.repo.harness.resolve(&pin).unwrap().is_none());
        assert!(h.repo.harness.for_each_ref(&captures).unwrap().is_empty());
        h.sup.hold_queue_for_tests(false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(merge_records(&h.journal()).is_empty(), "{in_progress}");
        assert_eq!(tip(&h), before, "{in_progress}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_waits_for_a_running_merge_to_stop() {
    // A merge that cannot stop at once (held at its start, past the cancel token) still runs
    // when the restart discards: discard waits for it, and keeps the directory, pin and refs
    // the merge reads when it does not stop within the wait.
    let h = H::new(Opts::default()).await;
    h.sup.set_merge_wait_for_tests(Duration::from_secs(1));
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_merge_start(held(&started, &release));
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until("t1's merge to start", || started.load(Ordering::SeqCst)).await;
    change_policy(&h).await;
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    // The merge still runs, so nothing it reads is gone.
    assert_eq!(h.sup.merging_for_tests(), Some(TaskId(1)));
    assert!(h.task_dir(1).is_dir());
    let session = h.lead_id();
    let pin = format!("refs/fusor/base/{session}/t1");
    assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
    let captures = format!("refs/fusor/capture/{session}/t1");
    assert!(!h.repo.harness.for_each_ref(&captures).unwrap().is_empty());
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Reconciled { report } if report.contains("t1 restart")
    )));
    // Let go, the merge sees the task cancelled and stops without merging.
    release.notify_one();
    until("t1's merge to stop", || h.sup.merging_for_tests().is_none()).await;
    assert!(merge_records(&h.journal()).is_empty());
    assert_eq!(tip(&h), before);
}

// ---- the lead's wait ----

#[tokio::test(flavor = "multi_thread")]
async fn the_leads_wait_wakes_when_an_entry_settles() {
    for (attended, file, to) in [
        (true, "a.txt", "merged"),
        (false, "build.rs", "parked"),
        (true, "build.rs", "lead_decision"),
    ] {
        // Attended, the user refuses the executable config.
        let approver = Scripted::yes();
        approver
            .script
            .lock()
            .unwrap()
            .push_back(fusor_agent::Answered {
                answer: Answer::No { comment: None },
                source: AnswerSource::User,
            });
        let h = H::new(Opts {
            attended,
            approver: Some(approver),
            ..Opts::default()
        })
        .await;
        h.sup.hold_queue_for_tests(true);
        let files = [(file, "x\n"), ("done.txt", "done\n")];
        to_review_with(
            &h,
            "t1",
            &files,
            &brief(&[file, "done.txt"], &["test -f done.txt"], false),
        )
        .await;
        accept(&h, "t1").await;
        drain(&h).await;
        let inbox = h.inbox.clone();
        let wait =
            tokio::spawn(
                async move { inbox.wait(Pause::EndTurn, &CancellationToken::new()).await },
            );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !wait.is_finished(),
            "the lead's wait ended with t1 in the queue"
        );
        h.sup.hold_queue_for_tests(false);
        let ev = tokio::time::timeout(Duration::from_secs(60), wait)
            .await
            .expect("the wait woke")
            .unwrap()
            .expect("events");
        let text: String = ev.iter().map(|e| e.text.clone()).collect();
        assert!(
            text.contains(&format!("task=\"t1\" state=\"{to}\"")),
            "{text}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leads_wait_covers_a_merge_between_its_move_and_event() {
    // Merged, and its event not yet queued: no task advances, none awaits the lead, yet the
    // merge still runs, so the wait goes on until its event arrives.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_merged_event(held(&started, &release));
    h.sup.hold_queue_for_tests(true);
    to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    drain(&h).await;
    let inbox = h.inbox.clone();
    let mut wait =
        tokio::spawn(async move { inbox.wait(Pause::EndTurn, &CancellationToken::new()).await });
    h.sup.hold_queue_for_tests(false);
    until("t1's merged event to be held", || {
        started.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    // The move to Merged woke the wait; it waits on.
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut wait)
            .await
            .is_err(),
        "the lead's wait ended before the merge's event"
    );
    release.notify_one();
    let ev = tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .expect("the wait woke")
        .unwrap()
        .expect("events");
    let text: String = ev.iter().map(|e| e.text.clone()).collect();
    assert!(text.contains("task=\"t1\" state=\"merged\""), "{text}");
}

// ---- reconcile ----

/// A session left with task t1 (`files`, accepted by `test -f done.txt`) in the merge queue,
/// as a crash leaves it: the live queue is held so it never runs.
async fn crashed_in_queue(o: Opts, files: &[(&str, &str)]) -> H {
    let h = H::new(o).await;
    h.sup.hold_queue_for_tests(true);
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    to_review_with(
        &h,
        "t1",
        files,
        &brief(&names, &["test -f done.txt"], false),
    )
    .await;
    accept(&h, "t1").await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_never_merges_unapproved_exec_config() {
    let h = crashed_in_queue(Opts::default(), BUILD).await;
    let before = tip(&h);
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "exec_config".into())]);
    assert_eq!(tip(&h), before);
    assert!(runtime_asks(&h).is_empty());
    assert!(keyed_approvals(&h.journal()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_queue_gate_run_journals_unreadable_leftovers() {
    // Ruling S28: reconcile's merge-queue gate runs journal the unreadable processes that may
    // be the task's, as the supervisor's gate runs do; one shown to be another's is not.
    use fusor_supervisor::gates::Unreaped;
    use fusor_tools::reap::Unreadable;
    let h = crashed_in_queue(Opts::default(), &[("done.txt", "done\n")]).await;
    let unreadable = |pid, may_be_task| Unreadable {
        pid: rustix::process::Pid::from_raw(pid).unwrap(),
        start: std::time::SystemTime::now(),
        may_be_task,
    };
    let mut deps = queue_deps(&h);
    deps.gate_reap_for_tests = Some(Arc::new(move |u: &mut Unreaped| {
        u.unreadable.push(unreadable(999_901, true));
        u.unreadable.push(unreadable(999_902, false));
    }));
    let from = h.journal().len();
    let merged = MergeQueue::finish_pending(h.lead.lock(), &deps)
        .await
        .unwrap();
    assert_eq!(merged.len(), 1, "{:?}", parks(&h.journal()));
    let j = h.journal().split_off(from);
    let runs = j
        .iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::GateRun {
                    task: Some(TaskId(1)),
                    ..
                }
            )
        })
        .count();
    let leftovers: Vec<(Option<TaskId>, i32, String, bool)> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::ProcessLeftover {
                task,
                pid,
                cmd,
                marked,
            } => Some((*task, *pid, cmd.clone(), *marked)),
            _ => None,
        })
        .collect();
    // A baseline and a compare run, each journalling the one that may be the task's, and
    // neither the other's.
    assert!(runs >= 2, "{j:?}");
    let task_one = (Some(TaskId(1)), 999_901, "(unreadable)".to_owned(), false);
    assert_eq!(
        leftovers.iter().filter(|l| **l == task_one).count(),
        runs,
        "{leftovers:?}"
    );
    assert!(leftovers.iter().all(|l| l.1 != 999_902), "{leftovers:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_queue_gate_run_journals_what_it_killed() {
    // Ruling S28 (review of Task 2, m1): reconcile's merge-queue gate runs journal the marked
    // process a gate command left behind and the run's reap killed.
    let pids = tempfile::tempdir().unwrap();
    let pid_file = pids.path().join("escapee.pid");
    let p = pid_file.display();
    // The acceptance command leaves a setsid'd sleep and waits until it is up.
    let leave = format!(
        "perl -MPOSIX -e 'POSIX::setsid(); open(my $f, \">\", \"{p}.tmp\"); print $f $$; \
         close $f; rename \"{p}.tmp\", \"{p}\"; exec \"sleep\", \"300\"' \
         >/dev/null 2>&1 </dev/null & \
         while [ ! -s {p} ]; do sleep 0.1; done; rm -f {p}; test -f done.txt"
    );
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    to_review_with(
        &h,
        "t1",
        &[("done.txt", "done\n")],
        &brief(&["done.txt"], &[&leave], false),
    )
    .await;
    accept(&h, "t1").await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    let from = h.journal().len();
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1, "{:?}", parks(&h.journal()));
    let j = h.journal().split_off(from);
    // Each run's records, from its `GateRun` to the next.
    let mut runs: Vec<Vec<&JournalEntry>> = Vec::new();
    for e in &j {
        match e {
            JournalEntry::GateRun {
                task: Some(TaskId(1)),
                ..
            } => runs.push(Vec::new()),
            _ => {
                if let Some(r) = runs.last_mut() {
                    r.push(e);
                }
            }
        }
    }
    // A baseline and a compare run, each killing the sleep its command left (the failing
    // baseline runs its command again, so it leaves two).
    assert!(runs.len() >= 2, "{j:?}");
    for r in &runs {
        assert!(
            r.iter().any(|e| matches!(
                e,
                JournalEntry::ProcessLeftover { task: Some(TaskId(1)), cmd, marked: true, .. }
                    if cmd.contains("sleep")
            )),
            "a gate run journalled no kill: {j:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_uses_the_original_sessions_approve_flag() {
    // The entry's own -p session had --approve-exec-config: it merges, approved up front in
    // that session.
    let h = crashed_in_queue(
        Opts {
            attended: false,
            approve_exec_config: true,
            ..Opts::default()
        },
        BUILD,
    )
    .await;
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].task, TaskId(1));
    assert_eq!(tip(&h), merged[0].commit);
    let approvals = keyed_approvals(&h.journal());
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].2, AnswerSource::UpFront);
    assert!(h.approver.asked().is_empty());
    assert!(merge_records(&h.journal()).contains(&("merged", TaskId(1))));
    // A session without it parks, though the reconciling run was started with the flag: the
    // run's own flag is no input to `finish_pending` at all.
    let h = crashed_in_queue(
        Opts {
            attended: false,
            ..Opts::default()
        },
        BUILD,
    )
    .await;
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "exec_config".into())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_parks_conflicts_and_changed_patches() {
    let h = with_lines(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    to_review(
        &h,
        "t1",
        &[("c.txt", "one\n"), ("done.txt", "done\n")],
        "test -f done.txt",
    )
    .await;
    let five = LINES.replace("5\n", "five\n");
    to_review(
        &h,
        "t2",
        &[("f.txt", &five), ("done.txt", "done\n")],
        "test -f done.txt",
    )
    .await;
    accept(&h, "t1").await;
    accept(&h, "t2").await;
    // Work merged meanwhile: c.txt conflicts with t1, and line 3 changes t2's context.
    let old = tip(&h);
    let three = LINES.replace("3\n", "three\n");
    let moved_tip = harness_commit(&h, &old, &[("c.txt", "other\n"), ("f.txt", &three)]);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &moved_tip, Some(&old))
        .unwrap();
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    let j = h.journal();
    assert_eq!(
        parks(&j),
        vec![
            (TaskId(1), "merge_conflict".into()),
            (TaskId(2), "patch_changed".into())
        ]
    );
    assert!(
        !moves(&j)
            .iter()
            .any(|m| m.2 == TaskState::Review && m.1 == TaskState::MergeQueue)
    );
    assert!(merge_records(&j).is_empty());
    assert_eq!(tip(&h), moved_tip);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_rolls_forward_an_advanced_intent() {
    // A crash after the advance and before `Merged`: the tip holds the intent's commit, so
    // reconcile finishes the merge once, and a second reconcile does nothing.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    let (before, commit) = intent_of(&h.journal(), 1);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&before))
        .unwrap();
    let deps = queue_deps(&h);
    let merged = MergeQueue::finish_pending(h.lead.lock(), &deps)
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].commit, commit);
    assert_eq!(merged[0].tip_before, before);
    assert_eq!(tip(&h), commit);
    assert_eq!(merged_count(&h.journal(), 1), 1);
    let again = MergeQueue::finish_pending(h.lead.lock(), &deps)
        .await
        .unwrap();
    assert!(again.is_empty());
    assert_eq!(merged_count(&h.journal(), 1), 1);
    assert_eq!(tip(&h), commit);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_reruns_an_intent_never_advanced() {
    // A crash after the intent and before the advance: the tip does not hold it, so the
    // entry runs again and merges once.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    let before = tip(&h);
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    assert_eq!(tip(&h), before);
    let deps = queue_deps(&h);
    let merged = MergeQueue::finish_pending(h.lead.lock(), &deps)
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].tip_before, before);
    assert_eq!(tip(&h), merged[0].commit);
    assert_eq!(merged_count(&h.journal(), 1), 1);
    assert!(
        MergeQueue::finish_pending(h.lead.lock(), &deps)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(merged_count(&h.journal(), 1), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_does_not_journal_merged_twice() {
    // A crash after `Merged` and before its move: reconcile finishes the move and returns
    // the merge, without a second `Merged`.
    let h = H::new(Opts::default()).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    to_review(&h, "t1", &[("done.txt", "done\n")], "test -f done.txt").await;
    accept(&h, "t1").await;
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    let (before, commit) = intent_of(&h.journal(), 1);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&before))
        .unwrap();
    journal_raw(
        &h,
        JournalEntry::Merged {
            task: TaskId(1),
            commit: commit.clone(),
        },
    );
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].commit, commit);
    let j = h.journal();
    assert_eq!(merged_count(&j, 1), 1);
    assert!(moved(
        &j,
        1,
        TaskState::MergeQueue,
        TaskState::Merged,
        "MergedGatesPass"
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_roll_forward_keeps_built_on_superseded() {
    // t2, built on t1's superseded step and kept, crashed after its advance: the rolled
    // forward merge carries BuiltOnSuperseded, as the live merge would.
    let h = H::new(Opts::default()).await;
    let s1 = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::Merged).await;
    to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
    let out = h
        .tool(
            "Plan",
            json!({"action": "supersede", "step": s1, "reason": "redo"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    accept(&h, "t2").await;
    until_state(&h, 2, TaskState::LeadDecision).await;
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(held(&started, &release));
    let out = review(&h, "keep_superseded", "t2", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("t2's merge intent", || started.load(Ordering::SeqCst)).await;
    let (before, commit) = intent_of(&h.journal(), 2);
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&before))
        .unwrap();
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1);
    let f = Flag::BuiltOnSuperseded {
        step: s1.parse().unwrap(),
    };
    assert!(merged[0].flags.contains(&f), "{:?}", merged[0].flags);
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_judges_supersedes_as_the_live_queue_does() {
    // Its own step superseded after the crash: Parked "superseded".
    let h = H::new(Opts::default()).await;
    h.sup.hold_queue_for_tests(true);
    let s = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
    accept(&h, "t1").await;
    journal_raw(
        &h,
        JournalEntry::Plan {
            entry: PlanEntry::Supersede {
                step: s.parse().unwrap(),
                by: None,
                reason: "redo".into(),
            },
        },
    );
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert!(merged.is_empty());
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "superseded".into())]);

    // Built on a superseded step: Parked "built_on_superseded"; kept: it merges.
    for keep in [false, true] {
        let h = H::new(Opts::default()).await;
        let s1 = to_review(&h, "t1", &[("a.txt", "a\n")], "test -f a.txt").await;
        accept(&h, "t1").await;
        until_state(&h, 1, TaskState::Merged).await;
        to_review(&h, "t2", &[("b.txt", "b\n")], "test -f b.txt").await;
        let out = h
            .tool(
                "Plan",
                json!({"action": "supersede", "step": s1, "reason": "redo"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        if keep {
            accept(&h, "t2").await;
            until_state(&h, 2, TaskState::LeadDecision).await;
            h.sup.hold_queue_for_tests(true);
            let out = review(&h, "keep_superseded", "t2", json!({})).await;
            assert!(!out.is_error, "{}", out.content);
        } else {
            h.sup.hold_queue_for_tests(true);
            accept(&h, "t2").await;
        }
        assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::MergeQueue));
        let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
            .await
            .unwrap();
        if keep {
            assert_eq!(merged.len(), 1, "{:?}", parks(&h.journal()));
            assert_eq!(merged[0].task, TaskId(2));
        } else {
            assert!(merged.is_empty());
            assert_eq!(
                parks(&h.journal()),
                vec![(TaskId(2), "built_on_superseded".into())]
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reconcile_honors_an_override_of_a_check_that_cannot_run_at_the_tip() {
    // As `an_override_covers_a_check_that_cannot_run_at_the_tip`, but the session crashes
    // with t1 back in the queue after the override: reconcile merges it too.
    let h = H::new(Opts::default()).await;
    let broken = h.repo.root.join("broken");
    let cmd = format!(
        "if [ -e {} ]; then kill -9 $$; fi; test -f done.txt",
        broken.display()
    );
    to_review(&h, "t1", &[("done.txt", "done\n")], &cmd).await;
    std::fs::write(&broken, "").unwrap();
    accept(&h, "t1").await;
    until_state(&h, 1, TaskState::LeadDecision).await;
    h.sup.hold_queue_for_tests(true);
    let out = review(
        &h,
        "override_gate",
        "t1",
        json!({"reason": "the check cannot run here"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::MergeQueue));
    let merged = MergeQueue::finish_pending(h.lead.lock(), &queue_deps(&h))
        .await
        .unwrap();
    assert_eq!(merged.len(), 1, "{:?}", parks(&h.journal()));
    assert!(
        merged[0].flags.contains(&Flag::GateOverride),
        "{:?}",
        merged[0].flags
    );
}

/// A commit on `parent` writing each `(path, content)`, straight into the harness repo.
fn harness_commit(h: &H, parent: &GitSha, files: &[(&str, &str)]) -> GitSha {
    let name = format!("refs/fusor/test/{}", fastrand_n());
    let mut s =
        format!("commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {parent}\n");
    for (path, t) in files {
        s.push_str(&format!(
            "M 100644 inline \"{path}\"\ndata {}\n{t}\n",
            t.len()
        ));
    }
    h.repo.harness.fast_import(s.as_bytes()).unwrap();
    h.repo.harness.resolve(&name).unwrap().unwrap()
}

// ---- the queue's task ----

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_task_ends_with_the_supervisor() {
    // Idle on its wake when the supervisor goes, the queue's task ends rather than wait
    // for good.
    let h = H::new(Opts::default()).await;
    let wake = h.sup.queue_wake_for_tests();
    let weak = Arc::downgrade(&h.sup);
    drop(h);
    until("the supervisor to drop", || weak.upgrade().is_none()).await;
    until("the queue's task to end", || Arc::strong_count(&wake) == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_rebase_also_requires_review_of_the_changed_patch() {
    let h = H::folder(Opts::default(), false).await;
    std::fs::write(h.repo.user.join("f.txt"), LINES).unwrap();
    check_changed_patch(h).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_folder_edit_during_review_does_not_deliver_an_old_result() {
    let h = H::folder(Opts::default(), false).await;
    let release = Arc::new(Notify::new());
    let started = Arc::new(AtomicBool::new(false));
    h.sup.set_before_delivery(held(&started, &release));
    h.router.sidekick("t1", writes_done("withdraw this work"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until("the review packet", || started.load(Ordering::SeqCst)).await;
    let cancel = h.tool(
        "Delegate",
        json!({"action":"cancel","task":"t1","reason":"withdraw"}),
    );
    let resume = async {
        until_state(&h, 1, TaskState::Cancelled).await;
        release.notify_one();
    };
    let (out, ()) = tokio::join!(cancel, resume);
    assert!(!out.is_error, "{}", out.content);
    h.sup.end_run(fusor_supervisor::RunEnd::Quit).await;
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::TaskResult {
            task: TaskId(1),
            ..
        }
    )));
    assert!(!drain(&h).await.contains("withdraw this work"));
}
