//! The merge queue end to end (Task 17): serial merges in the bare harness repo, the
//! merge-time approval of executable config, merged-tree gates, supersede and "built on",
//! withdrawing an entry, and reconcile's `finish_pending`, with fake providers, a fixture
//! repo and a scripted user.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::sup::*;
use common::{brief, git};
use fusor_agent::approval::nobody_can_answer;
use fusor_agent::{Answer, Asker, Pause};
use fusor_git::{BorrowerFactory, CheckoutFactory, TasksRoot};
use fusor_protocol::journal::{AnswerSource, JournalEntry, RecordedAnswer};
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, TaskBrief, TaskId, TaskState};
use fusor_supervisor::IdleHook;
use fusor_supervisor::Limits;
use fusor_supervisor::queue::{MergeQueue, QueueDeps};
use fusor_tools::LocalExec;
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
    until(&format!("t{task} in {s:?}"), || {
        h.sup.task_state(TaskId(task)) == Some(s)
    })
    .await;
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
    let h = with_lines(Opts::default()).await;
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

/// An acceptance command that runs for 60 s at merge time once `slow` exists.
fn slow_command(slow: &Path) -> String {
    format!(
        "if [ -e {} ]; then sleep 60; fi; test -f a.txt",
        slow.display()
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_aborts_a_merge_in_progress() {
    let h = H::new(Opts::default()).await;
    let slow = h.repo.root.join("slow");
    to_review(&h, "t1", &[("a.txt", "a\n")], &slow_command(&slow)).await;
    std::fs::write(&slow, "").unwrap();
    let before = tip(&h);
    let runs = h
        .journal()
        .iter()
        .filter(|e| matches!(e, JournalEntry::GateRun { .. }))
        .count();
    accept(&h, "t1").await;
    // The merge's baseline run is under way.
    until("the merge's gates", || {
        h.journal()
            .iter()
            .filter(|e| matches!(e, JournalEntry::GateRun { .. }))
            .count()
            > runs
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = std::time::Instant::now();
    let out = h
        .tool(
            "Delegate",
            json!({"action": "cancel", "task": "t1", "reason": "no"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // The gate run was killed by its mark, and the merge stopped before the cancel returned.
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(h.sup.merging_for_tests(), None);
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
        let slow = h.repo.root.join("slow");
        if !in_progress {
            h.sup.hold_queue_for_tests(true);
        }
        to_review(&h, "t1", &[("a.txt", "a\n")], &slow_command(&slow)).await;
        let before = tip(&h);
        std::fs::write(&slow, "").unwrap();
        let runs = h
            .journal()
            .iter()
            .filter(|e| matches!(e, JournalEntry::GateRun { .. }))
            .count();
        accept(&h, "t1").await;
        if in_progress {
            until("the merge's gates", || {
                h.journal()
                    .iter()
                    .filter(|e| matches!(e, JournalEntry::GateRun { .. }))
                    .count()
                    > runs
            })
            .await;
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

/// The reconcile deps over `h`'s repo.
fn queue_deps(h: &H) -> QueueDeps {
    let tasks = TasksRoot::open(h.sup.tasks_root()).unwrap();
    QueueDeps {
        store: h.repo.store.clone(),
        harness: h.repo.harness.clone(),
        exec: Arc::new(LocalExec),
        checkouts: Arc::new(BorrowerFactory::new(h.repo.harness.clone(), &tasks))
            as Arc<dyn CheckoutFactory>,
        limits: Limits::default(),
        tasks,
        user: h.repo.repo.clone(),
        parent_env: [
            ("PATH".to_owned(), std::env::var("PATH").unwrap()),
            (
                "HOME".to_owned(),
                h.repo.home.to_string_lossy().into_owned(),
            ),
        ]
        .into(),
        keep_remote: false,
    }
}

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
