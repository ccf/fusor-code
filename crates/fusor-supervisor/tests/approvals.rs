//! Approvals, clocks, denial limits and policy-hash parking (Task 16): the supervisor's
//! approver wrapping for sidekicks (Rulings 12, 44 and 70), the step clock stopped while an
//! ask is pending, the reviewer's denial limits, the `Hazard` park on a policy-file change and
//! the attended restart under the new policy (Ruling 87). Fake providers, a fixture repo, a
//! scripted user and a stub reviewer.

mod common;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::sup::*;
use fusor_agent::{Answer, Answered, ApprovalRequest, Approver, Asker};
use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{Policy, parse_rule};
use fusor_protocol::journal::{AnswerSource, JournalEntry};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_provider::retry::FakeClock;
use fusor_supervisor::{Limits, ReloadPolicy};
use serde_json::{Value, json};

// ---- helpers ----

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

/// Every `Parked` as `(task, reason)`.
fn parks(j: &[JournalEntry]) -> Vec<(TaskId, String)> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Parked { task, reason } => Some((*task, reason.clone())),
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

/// A sidekick turn running `command` in Bash.
fn bash(
    id: &str,
    command: &str,
) -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    call(id, "Bash", json!({ "command": command }))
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

/// The next events' texts, joined.
async fn events(h: &H) -> String {
    let ev = h.next_events().await.expect("an event");
    ev.iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Advances `clock` by `s` seconds; the fake clock's sleep only records the time.
fn tick(clock: &FakeClock, s: u64) {
    use futures::FutureExt;
    fusor_provider::retry::Clock::sleep(clock, Duration::from_secs(s))
        .now_or_never()
        .expect("the fake clock does not wait");
}

/// Waits up to 60 s for `f`.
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

/// The policy file the tests change: `~/.fusor/settings.json`, which the hash covers.
fn settings(h: &H) -> PathBuf {
    h.repo.fusor.join("settings.json")
}

/// Writes the policy file with `deny` as its deny rules.
fn write_settings(path: &std::path::Path, deny: &[&str]) {
    let v = json!({"permissions": {"deny": deny}});
    std::fs::write(path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
}

/// A reload that rebuilds `base` with the deny rules of `~/.fusor/settings.json`, as Task 21's
/// `prepare` rebuilds the base policy from the settings files.
fn reload_from(base: Policy, fusor: PathBuf, user: PathBuf) -> ReloadPolicy {
    Arc::new(move || {
        let mut p = base.clone();
        let Ok(text) = std::fs::read_to_string(fusor.join("settings.json")) else {
            return Ok(p);
        };
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        for r in v["permissions"]["deny"].as_array().into_iter().flatten() {
            let rule = parse_rule(
                r.as_str().unwrap_or_default(),
                RuleOrigin {
                    scope: Scope::User,
                    base_dir: user.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            p.deny.push(rule);
        }
        Ok(p)
    })
}

/// A stub reviewer (Ruling 12): answers from a script of `(seconds pending, yes)`, as
/// `AnswerSource::Reviewer`, and `Yes` once the script is spent. A pending answer advances
/// the fake clock while it is pending.
struct Reviewer {
    script: Mutex<VecDeque<(u64, bool)>>,
    clock: Mutex<Option<Arc<FakeClock>>>,
    asked: Mutex<Vec<ApprovalRequest>>,
}

impl Reviewer {
    fn new(script: &[(u64, bool)]) -> Arc<Reviewer> {
        Arc::new(Reviewer {
            script: Mutex::new(script.iter().copied().collect()),
            clock: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<ApprovalRequest> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl Approver for Reviewer {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        self.asked.lock().unwrap().push(req);
        let (secs, yes) = self.script.lock().unwrap().pop_front().unwrap_or((0, true));
        if secs > 0
            && let Some(c) = self.clock.lock().unwrap().clone()
        {
            tick(&c, secs);
        }
        Answered {
            answer: if yes {
                Answer::Yes
            } else {
                Answer::No {
                    comment: Some("not this one".into()),
                }
            },
            source: AnswerSource::Reviewer,
        }
    }
}

/// A harness with `reviewer` in front of the scripted user. `daemon` makes it unattended
/// with a policy that still asks, as a daemon run in `auto` will, so the denial limit parks
/// (Ruling 12); otherwise it is attended.
async fn with_reviewer(reviewer: &Arc<Reviewer>, daemon: bool) -> H {
    let h = H::new(Opts {
        attended: !daemon,
        policy_unattended: daemon.then_some(false),
        reviewer: Some(reviewer.clone() as Arc<dyn Approver>),
        ..Opts::default()
    })
    .await;
    *reviewer.clock.lock().unwrap() = Some(h.clock.clone());
    h
}

/// The command of each request in `asked`.
fn commands(asked: &[ApprovalRequest]) -> Vec<String> {
    asked
        .iter()
        .map(|r| r.input["command"].as_str().unwrap_or_default().to_owned())
        .collect()
}

// ---- the step clock and approvals ----

#[tokio::test(flavor = "multi_thread")]
async fn slow_approver_stops_the_step_clock() {
    let h = H::new(Opts::default()).await;
    // Every ask is pending for ten minutes of fake time.
    let clock = h.clock.clone();
    *h.approver.on_ask.lock().unwrap() = Some(Box::new(move |_| tick(&clock, 600)));
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", "sh ask.sh"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    // The sidekick's own work takes 25 minutes of a 30-minute budget.
    let c = h.clock.clone();
    h.router.before("t1", 2, move || tick(&c, 1_500));
    let mut b = done_brief();
    b.budget.wall_clock_s = 1_800;
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &b).await.is_error);
    let ev = events(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    // The asks were the sidekick's, and none of their pending time ran the clock.
    let asked = h.approver.asked();
    assert!(!asked.is_empty());
    assert!(
        asked.iter().all(|r| matches!(
            r.asker,
            Asker::Sidekick {
                task: TaskId(1),
                ..
            }
        )),
        "{asked:?}"
    );
    assert_eq!(status(&h, "t1").await["elapsed_s"], 1_500);
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_ask_counts_no_denial() {
    // No, No, then an ask pending ten minutes that ends Yes, then No: never three in a row.
    let reviewer = Reviewer::new(&[(0, false), (0, false), (600, true), (0, false)]);
    let h = with_reviewer(&reviewer, true).await;
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", "sh a1.sh"),
            bash("b2", "sh a2.sh"),
            bash("b3", "sh a3.sh"),
            bash("b4", "sh a4.sh"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    assert!(parks(&h.journal()).is_empty(), "{:?}", parks(&h.journal()));
    assert_eq!(
        commands(&reviewer.asked())[..4],
        ["sh a1.sh", "sh a2.sh", "sh a3.sh", "sh a4.sh"]
    );
    // The pending ask spent no step time.
    assert_eq!(status(&h, "t1").await["elapsed_s"], 0);
    // Nobody asked the user.
    assert!(h.approver.asked().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn deadline_lands_at_a_safe_point() {
    let h = H::new(Opts::default()).await;
    // A pending ask's ten minutes do not count; the work's do.
    let clock = h.clock.clone();
    *h.approver.on_ask.lock().unwrap() = Some(Box::new(move |_| tick(&clock, 600)));
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", "sh ask.sh"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    // The brief's wall clock is 600 s: the first request takes 500 and the second 200.
    let c = h.clock.clone();
    h.router.before("t1", 1, move || tick(&c, 500));
    let c = h.clock.clone();
    h.router.before("t1", 2, move || tick(&c, 200));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(
        header(&ev).contains("state=\"lead_decision\" status=\"over_budget\""),
        "{ev}"
    );
    // The deadline landed after the second call ran, before a third request.
    assert_eq!(h.router.sidekick_requests("t1").len(), 2);
    assert!(h.task_dir(1).join("work/done.txt").exists());
    // A raise resumes the same context.
    let out = review(&h, "raise_budget", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = events(&h).await;
    assert!(header(&ev).contains("state=\"review\""), "{ev}");
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
    h.router.sidekick_fake("t1").unwrap().assert_tool_pairing();
}

// ---- denial limits ----

#[tokio::test(flavor = "multi_thread")]
async fn reviewer_denials_park_after_three_in_a_row() {
    let script: Vec<_> = (1..=5)
        .map(|i| bash(&format!("b{i}"), &format!("sh a{i}.sh")))
        .chain([
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ])
        .collect();

    // Unattended: three Nos in a row park the task, and nothing more is asked or sent.
    let reviewer = Reviewer::new(&[(0, false), (0, false), (0, false)]);
    let h = with_reviewer(&reviewer, true).await;
    h.router.sidekick("t1", script.clone());
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"parked\""), "{ev}");
    assert!(ev.contains("3 times in a row"), "{ev}");
    until("t1 to go idle", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Parked) && !h.sup.task_holds_slot(TaskId(1))
    })
    .await;
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "denials".to_owned())]);
    assert!(
        moves(&h.journal())
            .iter()
            .any(|(t, _, to, e)| *t == TaskId(1) && *to == TaskState::Parked && e == "DenialLimit")
    );
    assert_eq!(reviewer.asked().len(), 3);
    assert_eq!(h.router.sidekick_requests("t1").len(), 3);
    assert!(h.approver.asked().is_empty());

    // Attended: the fourth ask goes to the user instead, and the task goes on.
    let reviewer = Reviewer::new(&[(0, false), (0, false), (0, false)]);
    let h = with_reviewer(&reviewer, false).await;
    h.router.sidekick("t1", script);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let mut ev = events(&h).await;
    assert!(ev.contains("kind=\"denials\""), "{ev}");
    assert!(ev.contains("now go to the user"), "{ev}");
    if !ev.contains("state=\"review\"") {
        ev = events(&h).await;
    }
    assert!(ev.contains("state=\"review\""), "{ev}");
    assert!(parks(&h.journal()).is_empty());
    assert_eq!(
        commands(&reviewer.asked()),
        ["sh a1.sh", "sh a2.sh", "sh a3.sh"]
    );
    let user = h.approver.asked();
    assert_eq!(commands(&user[..2]), ["sh a4.sh", "sh a5.sh"]);
    assert!(matches!(
        user[0].asker,
        Asker::Sidekick {
            task: TaskId(1),
            ..
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewer_denials_park_after_twenty_in_total() {
    // No, No, Yes, over and over: never three in a row, and the twentieth No is ask 29.
    let pattern: Vec<(u64, bool)> = (0..10)
        .flat_map(|_| [(0, false), (0, false), (0, true)])
        .collect();
    let reviewer = Reviewer::new(&pattern);
    let h = with_reviewer(&reviewer, true).await;
    let script: Vec<_> = (1..=35)
        .map(|i| bash(&format!("b{i}"), &format!("sh a{i}.sh")))
        .collect();
    h.router.sidekick("t1", script);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"parked\""), "{ev}");
    assert!(ev.contains("20 times in total"), "{ev}");
    assert_eq!(parks(&h.journal()), vec![(TaskId(1), "denials".to_owned())]);
    assert_eq!(reviewer.asked().len(), 29);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unavailable_reviewer_counts_no_denial() {
    // Nobody could answer (Ruling 70): its No counts toward nothing and is not journalled.
    struct Gone;
    #[async_trait]
    impl Approver for Gone {
        async fn ask(&self, _req: ApprovalRequest) -> Answered {
            fusor_agent::approval::nobody_can_answer()
        }
    }
    let h = H::new(Opts {
        attended: false,
        policy_unattended: Some(false),
        reviewer: Some(Arc::new(Gone)),
        ..Opts::default()
    })
    .await;
    let mut script: Vec<_> = (1..=4)
        .map(|i| bash(&format!("b{i}"), &format!("sh a{i}.sh")))
        .collect();
    script.push(blocked("r1", "nobody answers"));
    h.router.sidekick("t1", script);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("state=\"lead_decision\""), "{ev}");
    assert!(parks(&h.journal()).is_empty());
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::Approval { .. })),
        "an unavailable answer was journalled"
    );
}

// ---- policy-hash parking ----

#[tokio::test(flavor = "multi_thread")]
async fn policy_file_change_parks_tasks() {
    for attended in [true, false] {
        let h = H::new(Opts {
            attended,
            ..Opts::default()
        })
        .await;
        h.router.sidekick("t1", vec![blocked("r1", "how?")]);
        let s = h.add_step("the step").await;
        assert!(!h.start(&s, &done_brief()).await.is_error);
        let ev = events(&h).await;
        assert!(ev.contains("state=\"lead_decision\""), "{ev}");
        write_settings(&settings(&h), &["Bash(cat secret.txt)"]);
        // The lead's next safe point finds the change.
        let point = h.inbox.at_safe_point().await;
        let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
        assert!(ev.contains("kind=\"policy_changed\""), "{attended}: {ev}");
        // Named as quoted strings, so no file name can break the event's lines (review m5).
        assert!(
            ev.contains(&format!("{:?}", settings(&h))),
            "{attended}: {ev}"
        );
        assert!(ev.contains("t1"), "{ev}");
        assert_eq!(ev.contains("rebrief"), attended, "{attended}: {ev}");
        assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
        assert_eq!(
            parks(&h.journal()),
            vec![(TaskId(1), "policy_changed".to_owned())]
        );
        assert!(moves(&h.journal()).iter().any(|(t, from, to, e)| {
            *t == TaskId(1)
                && *from == TaskState::LeadDecision
                && *to == TaskState::Parked
                && e == "Hazard"
        }));
        assert_eq!(
            h.sup.task_saved_state(TaskId(1)),
            Some(TaskState::LeadDecision)
        );
        // The same change is reported once.
        let point = h.inbox.at_safe_point().await;
        assert!(point.events.is_empty(), "{:?}", point.events);
        let out = review(&h, "rebrief", "t1", json!({})).await;
        assert_eq!(out.is_error, !attended, "{attended}: {}", out.content);
        if !attended {
            assert!(out.content.contains("not valid"), "{}", out.content);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_hash_is_checked_at_each_safe_point() {
    let h = H::new(Opts::default()).await;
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
    // The file changes while the first request is answered.
    let path = settings(&h);
    h.router.before("t1", 1, move || write_settings(&path, &[]));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    // Parked before the second request was sent.
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert!(h.task_dir(1).join("work/done.txt").exists());
    assert!(!h.task_dir(1).join("work/more.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hazard_in_takeover_drops_the_write_root() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("did it"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("state=\"review\""), "{ev}");
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.overlay.write_roots(), vec![h.task_dir(1).join("work")]);
    write_settings(&settings(&h), &[]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert!(h.overlay.write_roots().is_empty());
    // The supervisor's tasks root still holds for the lead (Ruling 79).
    let p = h.overlay.apply(&h.policy, None);
    assert_eq!(p.tasks_dir.as_deref(), Some(h.sup.tasks_root()));
}

// ---- restart ----

/// A harness whose reload rebuilds the policy from `~/.fusor/settings.json`.
async fn reloading(attended: bool, limits: Limits) -> H {
    let repo = Repo::new();
    let allow = Opts::default().allow;
    let reload = reload_from(
        repo.policy(attended, &allow),
        repo.fusor.clone(),
        repo.user.clone(),
    );
    H::try_new(
        repo,
        Opts {
            attended,
            limits,
            reload_policy: Some(reload),
            ..Opts::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn hazard_parked_task_restarts_under_new_policy() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            call(
                "w1",
                "Write",
                json!({"file_path": "half.txt", "content": "half\n"}),
            ),
            call("r1", "Report", report("never sent")),
        ],
    );
    // The settings gain a deny rule while t1 runs.
    let path = settings(&h);
    h.router.before("t1", 1, move || {
        write_settings(&path, &["Bash(cat secret.txt)"]);
    });
    let s = h.add_step("write done.txt").await;
    let b = done_brief();
    assert!(!h.start(&s, &b).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert_eq!(
        parks(&h.journal()),
        vec![(TaskId(1), "policy_changed".to_owned())]
    );
    let tip = h
        .repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap();

    // t2 runs the newly denied command, then does the work.
    h.router.sidekick(
        "t2",
        vec![
            bash("b1", "cat secret.txt"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("\"t2\""), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"review\""), "{ev}");
    let j = h.journal();
    let restarted: Vec<_> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::TaskRestarted {
                task,
                new_task,
                policy_hashes,
            } => Some((*task, *new_task, policy_hashes.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(restarted.len(), 1, "{restarted:?}");
    assert_eq!((restarted[0].0, restarted[0].1), (TaskId(1), TaskId(2)));
    let hash = &restarted[0].2[&settings(&h)];
    assert_ne!(hash, "absent");
    // t2 was claimed with t1's brief, at the tip, in a new child session.
    let claimed = j
        .iter()
        .find_map(|e| match e {
            JournalEntry::TaskClaimed {
                task: TaskId(2),
                envelope,
                brief,
            } => Some((envelope.clone(), brief.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(claimed.1.goal, b.goal);
    assert_eq!(claimed.1.acceptance, b.acceptance);
    assert_eq!(claimed.0.base_sha, tip);
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 2);
    // The new deny rule held for t2's sidekick, and nobody was asked about it.
    let sk: String = h
        .router
        .sidekick_requests("t2")
        .iter()
        .map(request_text)
        .collect();
    assert!(sk.contains("permission denied"), "{sk}");
    assert!(
        !commands(&h.approver.asked()).contains(&"cat secret.txt".to_owned()),
        "{:?}",
        h.approver.asked()
    );
    // No second Hazard.
    assert_eq!(parks(&j), vec![(TaskId(1), "policy_changed".to_owned())]);
    let point = h.inbox.at_safe_point().await;
    assert!(point.events.is_empty(), "{:?}", point.events);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Review));
}

#[tokio::test(flavor = "multi_thread")]
async fn hazard_parked_task_stays_parked_unattended() {
    let h = reloading(false, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    events(&h).await;
    write_settings(&settings(&h), &["Bash(cat secret.txt)"]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert!(h.task_dir(1).join("work").is_dir());
    let pin = format!("refs/fusor/base/{}/t1", h.lead_id());
    assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::TaskRestarted { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebrief_with_a_brief_does_not_restart() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    events(&h).await;
    // From Lead decision, a rebrief still needs its brief.
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("missing `brief`"), "{}", out.content);
    write_settings(&settings(&h), &[]);
    h.inbox.at_safe_point().await;
    // A restart runs the task's own brief: a new one is refused.
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(done_brief()).unwrap()}),
    )
    .await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("without `brief`"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_uses_no_attempt_and_no_decision() {
    let h = reloading(true, Limits::default()).await;
    // Attempt 1 fails its gate; attempt 2 reports Blocked four times, answered three times.
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first try")),
            blocked("r1", "one?"),
            blocked("r2", "two?"),
            blocked("r3", "three?"),
            blocked("r4", "four?"),
        ],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    for n in 1..=3 {
        let ev = events(&h).await;
        assert!(ev.contains("status=\"blocked\""), "{n}: {ev}");
        let out = review(&h, "answer", "t1", json!({"text": format!("answer {n}")})).await;
        assert!(!out.is_error, "{n}: {}", out.content);
    }
    let ev = events(&h).await;
    assert!(ev.contains("status=\"blocked\""), "{ev}");
    assert_eq!(status(&h, "t1").await["attempt"], 2);
    // The step's decisions are used: a rebrief with a brief is refused.
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(done_brief()).unwrap()}),
    )
    .await;
    assert!(out.is_error, "{}", out.content);
    write_settings(&settings(&h), &[]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    // t2 fails its gate too, with no attempt left.
    h.router
        .sidekick("t2", vec![call("r5", "Report", report("restarted"))]);
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(status(&h, "t2").await["attempt"], 2);
    let ev = events(&h).await;
    assert!(
        header(&ev).contains("task=\"t2\" state=\"takeover\""),
        "{ev}"
    );
    let restart = moves(&h.journal())
        .into_iter()
        .find(|(t, from, _, e)| *t == TaskId(1) && *from == TaskState::Parked && e == "Rebrief")
        .unwrap();
    assert_eq!(restart.2, TaskState::Cancelled);
}

/// Whether `pid` is alive.
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 sends nothing; it only checks that the pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_removes_old_checkout_and_refs() {
    let h = reloading(true, Limits::default()).await;
    // Attempt 1 fails its gate (a capture ref); attempt 2 starts a process that leaves its
    // group but keeps the task's mark, then the policy changes.
    let script = "perl -MPOSIX -e 'POSIX::setsid(); open(my $f, \">\", \"pid\"); print $f $$; \
                  close $f; exec \"sleep\", \"300\"' >/dev/null 2>&1 </dev/null &\n\
                  while [ ! -s pid ]; do sleep 0.1; done\n";
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first try")),
            call(
                "w0",
                "Write",
                json!({"file_path": "spawn.sh", "content": script}),
            ),
            bash("b0", "sh spawn.sh"),
            call(
                "w1",
                "Write",
                json!({"file_path": "later.txt", "content": "later\n"}),
            ),
            call("r1", "Report", report("never sent")),
        ],
    );
    let path = settings(&h);
    h.router.before("t1", 4, move || write_settings(&path, &[]));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    let dir = h.task_dir(1);
    let pid: i32 = std::fs::read_to_string(dir.join("work/pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let session = h.lead_id();
    let captures = format!("refs/fusor/capture/{session}/t1");
    assert!(!h.repo.harness.for_each_ref(&captures).unwrap().is_empty());
    h.router.sidekick("t2", writes_done("did it"));
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    // t1's processes are reaped, its directory is gone, and then its refs.
    until("t1's process to end", || !alive(pid)).await;
    assert!(!dir.exists(), "{} is left", dir.display());
    let base = format!("refs/fusor/base/{session}/t1");
    assert!(h.repo.harness.resolve(&base).unwrap().is_none());
    assert!(
        h.repo.harness.for_each_ref(&captures).unwrap().is_empty(),
        "{:?}",
        h.repo.harness.for_each_ref(&captures)
    );
    // t2's pin is there while its checkout is.
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"review\""), "{ev}");
    let pin = format!("refs/fusor/base/{session}/t2");
    assert!(h.repo.harness.resolve(&pin).unwrap().is_some());
    assert!(h.task_dir(2).join("work").is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekicks_safe_point_parks_every_live_task() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s1 = h.add_step("step one").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    // t1's driver generation differs from t2's: t2's driver must still move t1.
    h.sup.bump_generation(TaskId(1));
    h.router.sidekick("t2", writes_done("did it"));
    let path = settings(&h);
    h.router.before("t2", 1, move || write_settings(&path, &[]));
    let s2 = h.add_step("step two").await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(
        ev.contains("kind=\"policy_changed\" tasks=\"t1 t2\""),
        "{ev}"
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Parked));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_after_a_policy_change_runs_under_the_rebuilt_policy() {
    let h = reloading(true, Limits::default()).await;
    write_settings(&settings(&h), &["Bash(cat secret.txt)"]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("No task was running"), "{ev}");
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", "cat secret.txt"),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
    let sk: String = h
        .router
        .sidekick_requests("t1")
        .iter()
        .map(request_text)
        .collect();
    assert!(sk.contains("permission denied"), "{sk}");
    assert!(parks(&h.journal()).is_empty());
    // The rebuild is journalled with the hashes it was built from (review m4).
    let rebuilt: Vec<_> = h
        .journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::PolicyRebuilt { policy_hashes } => Some(policy_hashes),
            _ => None,
        })
        .collect();
    assert_eq!(rebuilt.len(), 1, "{rebuilt:?}");
    assert_ne!(rebuilt[0][&settings(&h)], "absent");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebrief_racing_a_policy_change_is_refused() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    events(&h).await;
    // The file changes with no safe point before the rebrief: its admission finds it and
    // parks t1, so the rebrief's new brief is not run as a restart.
    write_settings(&settings(&h), &[]);
    let mut b = done_brief();
    b.goal = "a different goal".into();
    let out = review(
        &h,
        "rebrief",
        "t1",
        json!({"brief": serde_json::to_value(&b).unwrap()}),
    )
    .await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("is parked"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    assert_eq!(h.sup.task_state(TaskId(2)), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hazard_cancels_a_retracted_steps_task() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", writes_done("did it"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("state=\"review\""), "{ev}");
    let out = h
        .tool(
            "Plan",
            json!({"action": "retract", "step": s, "reason": "not wanted"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
    write_settings(&settings(&h), &[]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("retracted steps are cancelled: t1"), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    assert!(parks(&h.journal()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_request_is_checked() {
    let h = H::new(Opts::default()).await;
    // Attempt 1's only request is its Report, so no safe point follows it: the change made
    // while it is answered is found before attempt 2's session sends its first request.
    h.router.sidekick(
        "t1",
        vec![
            call("r0", "Report", report("first try")),
            call("r1", "Report", report("never sent")),
        ],
    );
    let path = settings(&h);
    h.router.before("t1", 1, move || write_settings(&path, &[]));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    until("t1 to be parked", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Parked)
    })
    .await;
    // Attempt 2 started no session.
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 1);
}

/// A reviewer that never answers t1's asks, and says Yes to every other task's.
struct Stuck {
    asked: Mutex<usize>,
}

#[async_trait]
impl Approver for Stuck {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        if matches!(
            req.asker,
            Asker::Sidekick {
                task: TaskId(1),
                ..
            }
        ) {
            *self.asked.lock().unwrap() += 1;
            std::future::pending::<()>().await;
        }
        Answered {
            answer: Answer::Yes,
            source: AnswerSource::Reviewer,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hazard_during_a_pending_ask_releases_the_clock() {
    let stuck = Arc::new(Stuck {
        asked: Mutex::new(0),
    });
    let h = H::new(Opts {
        reviewer: Some(stuck.clone() as Arc<dyn Approver>),
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", vec![bash("b1", "sh ask.sh")]);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    until("t1's ask", || *stuck.asked.lock().unwrap() == 1).await;
    // The policy changes while the ask is pending: the hazard ends the session, and the
    // dropped ask must release the step clock.
    write_settings(&settings(&h), &[]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Parked));
    h.router.sidekick("t2", writes_done("did it"));
    let c = h.clock.clone();
    h.router.before("t2", 2, move || tick(&c, 100));
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t2\" state=\"review\""), "{ev}");
    assert_eq!(status(&h, "t2").await["elapsed_s"], 100);
}

/// A harness whose reload runs `during(n)` on its `n`th call (from 1) before returning the
/// base policy as `edit` changes it; returns the harness and the call count.
async fn reload_hook(
    during: impl Fn(usize, &std::path::Path) + Send + Sync + 'static,
    edit: impl Fn(&mut Policy) + Send + Sync + 'static,
) -> (H, Arc<Mutex<usize>>) {
    let repo = Repo::new();
    let allow = Opts::default().allow;
    let base = repo.policy(true, &allow);
    let path = repo.fusor.join("settings.json");
    let calls = Arc::new(Mutex::new(0));
    let c = calls.clone();
    let reload: ReloadPolicy = Arc::new(move || {
        let n = {
            let mut c = c.lock().unwrap();
            *c += 1;
            *c
        };
        during(n, &path);
        let mut p = base.clone();
        edit(&mut p);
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
    (h, calls)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_during_the_rebuild_is_rebuilt_again() {
    // The file changes again while the first rebuild reads it.
    let (h, calls) = reload_hook(
        |n, path| {
            if n == 1 {
                write_settings(path, &["Bash(cat other.txt)"]);
            }
        },
        |_| {},
    )
    .await;
    write_settings(&settings(&h), &[]);
    h.router.sidekick("t1", writes_done("did it"));
    let s = h.add_step("write done.txt").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(*calls.lock().unwrap(), 2);
    // The lead is told of the change, then gets the result.
    let mut ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    if !ev.contains("state=\"review\"") {
        ev = events(&h).await;
    }
    assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
    // The baseline is the files the policy was built from: no hazard follows.
    let point = h.inbox.at_safe_point().await;
    assert!(point.events.is_empty(), "{:?}", point.events);
    assert!(parks(&h.journal()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_keep_changing_refuse_the_admission() {
    let (h, _) = reload_hook(
        |n, path| write_settings(path, &[&format!("Bash(cat f{n}.txt)")]),
        |_| {},
    )
    .await;
    write_settings(&settings(&h), &[]);
    let s = h.add_step("write done.txt").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("kept changing"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_may_not_change_the_mode_or_unattended() {
    // A rebuilt policy that changed how the run approves is refused, whichever it changed.
    type Edit = fn(&mut Policy);
    let edits: [(&str, Edit); 2] = [
        ("unattended", |p| p.unattended = !p.unattended),
        ("mode", |p| {
            p.mode = fusor_policy::PermissionMode::BypassPermissions
        }),
    ];
    for (what, edit) in edits {
        let (h, _) = reload_hook(|_, _| {}, edit).await;
        write_settings(&settings(&h), &[]);
        let s = h.add_step("write done.txt").await;
        let out = h.start(&s, &done_brief()).await;
        assert!(out.is_error, "{what}: {}", out.content);
        assert!(out.content.contains(what), "{what}: {}", out.content);
        assert_eq!(h.sup.task_state(TaskId(1)), None, "{what}");
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, JournalEntry::PolicyRebuilt { .. })),
            "{what}"
        );
    }
}
