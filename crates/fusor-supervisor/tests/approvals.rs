//! Approvals, clocks, denial limits and live policy changes (Task 16): the supervisor's
//! approver wrapping for sidekicks (Rulings 12, 44 and 70), the step clock stopped while an
//! ask is pending, the reviewer's denial limits, a policy-file change rebuilt and applied from
//! the next tool call of every session, and the attended restart of a task claimed before it
//! (Ruling 87, amended 2026-11-13). Fake providers, a fixture repo, a scripted user and a stub
//! reviewer.

mod common;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use common::sup::*;
use fusor_agent::{Answer, Answered, ApprovalCoverage, ApprovalRequest, Approver, Asker};
use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{GrantScope, PermissionMode, Policy, parse_rule};
use fusor_protocol::journal::{AnswerSource, JournalEntry};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_provider::retry::FakeClock;
use fusor_supervisor::{Limits, ModeSwitch, ReloadPolicy};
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

/// Writes the policy file with `deny` as its deny rules, whole: through a temporary file and
/// a rename, so no check reads it half written.
fn write_settings(path: &std::path::Path, deny: &[&str]) {
    let v = json!({"permissions": {"deny": deny}});
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    std::fs::rename(&tmp, path).unwrap();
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
        if let Some(m) = v["permissions"]["defaultMode"].as_str() {
            p.mode = fusor_policy::PermissionMode::parse(m).ok_or("an unknown defaultMode")?;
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
    /// Who every answer is from: `Reviewer`, or `Unavailable` for a reviewer that cannot
    /// answer.
    source: AnswerSource,
}

impl Reviewer {
    fn new(script: &[(u64, bool)]) -> Arc<Reviewer> {
        Self::from(script, AnswerSource::Reviewer)
    }

    /// A reviewer whose every answer is a No nobody gave (`AnswerSource::Unavailable`).
    fn unavailable() -> Arc<Reviewer> {
        Self::from(&[(0, false); 16], AnswerSource::Unavailable)
    }

    fn from(script: &[(u64, bool)], source: AnswerSource) -> Arc<Reviewer> {
        Arc::new(Reviewer {
            script: Mutex::new(script.iter().copied().collect()),
            clock: Mutex::new(None),
            asked: Mutex::new(Vec::new()),
            source,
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
            source: self.source,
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
async fn a_no_nobody_gave_counts_no_denial() {
    // Done-when row 3 (final coverage review m5): a No from `AnswerSource::Unavailable` is
    // the fail-closed answer of a reviewer that cannot answer. It counts toward no denial
    // limit and is never journalled, so five of them, past the limit of three in a row,
    // park nothing in an unattended run.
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
    let reviewer = Reviewer::unavailable();
    let h = with_reviewer(&reviewer, true).await;
    h.router.sidekick("t1", script);
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
    assert!(!ev.contains("kind=\"denials\""), "{ev}");
    assert_eq!(reviewer.asked().len(), 5);
    assert!(h.approver.asked().is_empty());
    let j = h.journal();
    assert!(parks(&j).is_empty(), "{j:?}");
    assert!(
        !moves(&j).iter().any(|(_, _, _, e)| e == "DenialLimit"),
        "{j:?}"
    );
    assert!(
        !j.iter().any(|e| matches!(e, JournalEntry::Approval { .. })),
        "an Unavailable answer was journalled: {j:?}"
    );
}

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

// ---- policy changes apply live (Ruling 87, amended 2026-11-13) ----

/// The command the tests' policy changes deny, allowed until then.
const SECRET: &str = "cat secret.txt";

/// Options whose policy allows [`SECRET`] and whose reload rebuilds it from
/// `~/.fusor/settings.json`, filled in by [`reloading_opts`].
fn live_opts(attended: bool) -> Opts {
    let mut allow = Opts::default().allow;
    allow.push(format!("Bash({SECRET})"));
    Opts {
        attended,
        allow,
        ..Opts::default()
    }
}

/// A harness for `o` whose reload rebuilds its policy from `~/.fusor/settings.json`.
async fn reloading_opts(mut o: Opts) -> H {
    let repo = Repo::new();
    o.reload_policy = Some(reload_from(
        repo.policy(o.attended, &o.allow),
        repo.fusor.clone(),
        repo.user.clone(),
    ));
    H::try_new(repo, o).await.unwrap()
}

/// As [`reloading_opts`] over [`live_opts`], with `limits`.
async fn reloading(attended: bool, limits: Limits) -> H {
    reloading_opts(Opts {
        limits,
        ..live_opts(attended)
    })
    .await
}

/// The text of request `n` (from 0) of `task`'s sidekick, which holds every tool result
/// before it.
fn request(h: &H, task: &str, n: usize) -> String {
    request_text(&h.router.sidekick_requests(task)[n])
}

/// Every `PolicyRebuilt` entry's hashes.
fn rebuilds(h: &H) -> Vec<std::collections::BTreeMap<PathBuf, String>> {
    h.journal()
        .into_iter()
        .filter_map(|e| match e {
            JournalEntry::PolicyRebuilt { policy_hashes } => Some(policy_hashes),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_file_change_applies_live() {
    for attended in [true, false] {
        let h = reloading(attended, Limits::default()).await;
        // Attended, a finished task sits in Review while the policy changes.
        let live = if attended {
            h.router.sidekick("t1", writes_done("did it"));
            let s = h.add_step("finished step").await;
            assert!(!h.start(&s, &done_brief()).await.is_error);
            let ev = events(&h).await;
            assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
            "t2"
        } else {
            "t1"
        };
        // The running task's first call runs; the file changes while its second request is
        // answered, and its second call is denied.
        h.router.sidekick(
            live,
            vec![
                bash("b1", SECRET),
                bash("b2", SECRET),
                bash("b3", SECRET),
                blocked("r1", "denied"),
            ],
        );
        let path = settings(&h);
        h.router.before(live, 2, move || {
            write_settings(&path, &[&format!("Bash({SECRET})")])
        });
        let s = h.add_step("running step").await;
        assert!(!h.start(&s, &done_brief()).await.is_error);
        let mut ev = events(&h).await;
        if !ev.contains("state=\"lead_decision\"") {
            ev.push_str(&events(&h).await);
        }
        assert!(ev.contains("kind=\"policy_changed\""), "{attended}: {ev}");
        assert!(
            ev.contains(&format!("{:?}", settings(&h))),
            "{attended}: {ev}"
        );
        assert!(ev.contains("from its next tool call"), "{attended}: {ev}");
        assert_eq!(ev.contains("rebrief"), attended, "{attended}: {ev}");
        assert!(
            ev.contains(&format!("task=\"{live}\" state=\"lead_decision\"")),
            "{attended}: {ev}"
        );
        // Call 1 ran under the old policy; call 2, the first after the change, under the new
        // one (review M1: from the very next tool call).
        assert!(
            !request(&h, live, 1).contains("permission denied"),
            "{attended}"
        );
        assert!(
            request(&h, live, 2).contains("permission denied"),
            "{attended}"
        );
        // Nothing was parked, and the rebuild is journalled once.
        assert!(parks(&h.journal()).is_empty(), "{attended}");
        assert_eq!(rebuilds(&h).len(), 1, "{attended}");
        if attended {
            // The finished task kept its state and result, and is accepted.
            assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
            let out = review(&h, "accept", "t1", json!({})).await;
            assert!(!out.is_error, "{}", out.content);
        }
        // The same change is reported once.
        let point = h.inbox.at_safe_point().await;
        assert!(point.events.is_empty(), "{attended}: {:?}", point.events);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_flag_file_is_hashed_and_reloaded_with_the_rest() {
    // Task 21's carry: the `--settings` file is one of the policy files, so `SessionInit`
    // hashes it and a change to it rebuilds the policy like any other.
    let repo = Repo::new();
    let flag = repo.root.join("flag-settings.json");
    write_settings(&flag, &[]);
    let mut o = live_opts(true);
    o.settings_flag = Some(flag.clone());
    o.reload_policy = Some(reload_from(
        repo.policy(o.attended, &o.allow),
        repo.fusor.clone(),
        repo.user.clone(),
    ));
    let h = H::try_new(repo, o).await.unwrap();
    let init = h
        .journal()
        .into_iter()
        .find_map(|e| match e {
            JournalEntry::SessionInit { policy_hashes, .. } => Some(policy_hashes),
            _ => None,
        })
        .unwrap();
    assert!(init.contains_key(&flag), "{init:?}");
    write_settings(&flag, &[&format!("Bash({SECRET})")]);
    h.inbox.at_safe_point().await;
    let r = rebuilds(&h);
    assert_eq!(r.len(), 1, "{r:?}");
    assert_ne!(r[0].get(&flag), init.get(&flag));
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_hash_is_checked_at_each_safe_point() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", SECRET),
            bash("b2", SECRET),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    // The file changes while the first request is answered; the safe point before the
    // second request finds it.
    let path = settings(&h);
    h.router.before("t1", 1, move || {
        write_settings(&path, &[&format!("Bash({SECRET})")])
    });
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
    // The change landed while the first request was answered, so the first call after it,
    // that request's own, ran under the new policy (review M1).
    assert!(request(&h, "t1", 1).contains("permission denied"));
    assert!(parks(&h.journal()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_reaches_a_paused_session() {
    let h = reloading(true, Limits::default()).await;
    // t1 waits for an answer in its paused session while t2's safe point finds the change.
    h.router.sidekick(
        "t1",
        vec![
            blocked("r1", "how?"),
            bash("b1", SECRET),
            blocked("r2", "denied"),
        ],
    );
    let s1 = h.add_step("step one").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    h.router.sidekick("t2", writes_done("did it"));
    let path = settings(&h);
    h.router.before("t2", 1, move || {
        write_settings(&path, &[&format!("Bash({SECRET})")])
    });
    let s2 = h.add_step("step two").await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    let mut ev = events(&h).await;
    if !ev.contains("task=\"t2\"") {
        ev.push_str(&events(&h).await);
    }
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    // Answered, t1's same session goes on under the new policy.
    let out = review(&h, "answer", "t1", json!({"text": "go on"})).await;
    assert!(!out.is_error, "{}", out.content);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 2);
    assert!(request(&h, "t1", 2).contains("permission denied"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_in_takeover_keeps_the_leads_overlay() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick("t1", writes_done("did it"));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("state=\"review\""), "{ev}");
    let out = review(&h, "take_over", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    let keep = h.overlay.keep_remote_credentials();
    write_settings(&settings(&h), &[&format!("Bash({SECRET})")]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Takeover));
    // The lead's next call runs under the rebuilt policy, with its takeover write root, the
    // supervisor's tasks root (Ruling 79) and its credential setting (review D2) kept.
    let p = h.overlay.apply(&h.policy, None);
    let input = json!({ "command": SECRET });
    let call = fusor_policy::ToolCall {
        tool: "Bash",
        input: &input,
        cwd: &h.repo.user,
    };
    assert!(matches!(
        fusor_policy::evaluate(&p, &call),
        fusor_protocol::Decision::Deny { .. }
    ));
    assert_eq!(h.overlay.write_roots(), vec![h.task_dir(1).join("work")]);
    assert_eq!(p.extra_write_roots, vec![h.task_dir(1).join("work")]);
    assert_eq!(p.tasks_dir.as_deref(), Some(h.sup.tasks_root()));
    assert_eq!(h.overlay.keep_remote_credentials(), keep);
}

// ---- restart ----

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_policy_lets_the_lead_restart() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let h = Arc::new(reloading(true, Limits::default()).await);
    // t1 is held in its first request while the policy changes, so it is Running.
    let go = Arc::new(AtomicBool::new(false));
    // Released on any exit, so a failing run never leaves the hold spinning.
    struct Release(Arc<AtomicBool>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }
    let _release = Release(go.clone());
    let g = go.clone();
    let path = settings(&h);
    h.router.before("t1", 1, move || {
        write_settings(&path, &[&format!("Bash({SECRET})")]);
        while !g.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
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
    let s = h.add_step("write done.txt").await;
    let b = done_brief();
    assert!(!h.start(&s, &b).await.is_error);
    until("the change", || settings(&h).exists()).await;
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert!(ev.contains("t1"), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Running));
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
            bash("b1", SECRET),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it")),
        ],
    );
    // The restart waits for t1's driver, which the hold keeps busy until released.
    let h2 = h.clone();
    let restart = tokio::spawn(async move { review(&h2, "rebrief", "t1", json!({})).await });
    until("t1 to be cancelled", || {
        h.sup.task_state(TaskId(1)) == Some(TaskState::Cancelled)
    })
    .await;
    go.store(true, SeqCst);
    let out = restart.await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("\"t2\""), "{}", out.content);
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
    assert_ne!(restarted[0].2[&settings(&h)], "absent");
    // t2 was claimed with t1's brief, at the tip, in a new child session.
    let claimed = j
        .iter()
        .find_map(|e| match e {
            JournalEntry::TaskClaimed {
                task: TaskId(2),
                envelope,
                brief,
                ..
            } => Some((envelope.clone(), brief.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(claimed.1.goal, b.goal);
    assert_eq!(claimed.1.acceptance, b.acceptance);
    assert_eq!(claimed.0.base_sha, Some(tip));
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 2);
    // The new deny rule held for t2's sidekick.
    assert!(request(&h, "t2", 1).contains("permission denied"));
    assert!(parks(&j).is_empty());
    // t2 started under the new policy, so it cannot be restarted.
    let out = review(&h, "rebrief", "t2", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(2)), Some(TaskState::Review));
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_stays_refused_unattended() {
    let h = reloading(false, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    events(&h).await;
    write_settings(&settings(&h), &[&format!("Bash({SECRET})")]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert!(!ev.contains("rebrief"), "{ev}");
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("attended only"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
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
async fn a_rebrief_with_no_brief_needs_a_policy_change() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    events(&h).await;
    // With no policy change since t1 started, a rebrief still needs its brief.
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("missing `brief`"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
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
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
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
    // t1 was cancelled by the restart, which used no decision.
    let restart = moves(&h.journal())
        .into_iter()
        .find(|(t, _, to, _)| *t == TaskId(1) && *to == TaskState::Cancelled)
        .unwrap();
    assert_eq!(restart.1, TaskState::LeadDecision);
    assert_eq!(restart.3, "Cancel");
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
    // group but keeps the task's mark, the policy changes, and it reports Blocked.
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
            blocked("r1", "how?"),
        ],
    );
    let path = settings(&h);
    h.router.before("t1", 4, move || write_settings(&path, &[]));
    let s = h.add_step("write done.txt").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let mut ev = events(&h).await;
    if !ev.contains("state=\"lead_decision\"") {
        ev.push_str(&events(&h).await);
    }
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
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
async fn a_start_after_a_policy_change_runs_under_the_rebuilt_policy() {
    let h = reloading(true, Limits::default()).await;
    write_settings(&settings(&h), &[&format!("Bash({SECRET})")]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", SECRET),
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
    assert!(request(&h, "t1", 1).contains("permission denied"));
    // The rebuild is journalled with the hashes it was built from (review m4).
    let rebuilt = rebuilds(&h);
    assert_eq!(rebuilt.len(), 1, "{rebuilt:?}");
    assert_ne!(rebuilt[0][&settings(&h)], "absent");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_request_is_checked() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let h = reloading(true, Limits::default()).await;
    let go = Arc::new(AtomicBool::new(false));
    h.router.sidekick("t1", writes_done("did it"));
    h.router.sidekick(
        "t2",
        vec![
            bash("b1", SECRET),
            call(
                "w1",
                "Write",
                json!({"file_path": "done.txt", "content": "done\n"}),
            ),
            call("r1", "Report", report("did it too")),
        ],
    );
    let g = go.clone();
    h.router.before("t1", 1, move || {
        while !g.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    // The change lands after t1's last safe point; t1 then reports and frees the slot.
    let path = settings(&h);
    h.router.before("t1", 2, move || {
        write_settings(&path, &[&format!("Bash({SECRET})")])
    });
    let s1 = h.add_step("step one").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    let s2 = h.add_step("step two").await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    go.store(true, SeqCst);
    until("t2 in review", || {
        h.sup.task_state(TaskId(2)) == Some(TaskState::Review)
    })
    .await;
    // t2's first request ran under the new policy: its first call was denied.
    assert!(request(&h, "t2", 1).contains("permission denied"));
    assert!(parks(&h.journal()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hazard_during_a_pending_ask_releases_the_clock() {
    // The ask is dropped by a restart's cancel rather than a hazard park, which policy
    // changes no longer cause (Ruling 87, amended 2026-11-13).
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    struct Hang(AtomicBool);
    #[async_trait]
    impl Approver for Hang {
        async fn ask(&self, _req: ApprovalRequest) -> Answered {
            self.0.store(true, SeqCst);
            futures::future::pending().await
        }
    }
    let hang = Arc::new(Hang(AtomicBool::new(false)));
    let h = H::new(Opts {
        attended: true,
        reviewer: Some(hang.clone() as Arc<dyn Approver>),
        ..Opts::default()
    })
    .await;
    h.router.sidekick(
        "t1",
        vec![bash("b1", "sh ask.sh"), call("r1", "Report", report("x"))],
    );
    let s = h.add_step("write done.txt").await;
    let mut b = done_brief();
    b.budget.wall_clock_s = 1_800;
    assert!(!h.start(&s, &b).await.is_error);
    until("the ask", || hang.0.load(SeqCst)).await;
    write_settings(&settings(&h), &[]);
    h.inbox.at_safe_point().await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Running));
    h.router.sidekick("t2", writes_done("did it"));
    let c = h.clock.clone();
    h.router.before("t2", 2, move || tick(&c, 100));
    let out = review(&h, "rebrief", "t1", json!({})).await;
    assert!(!out.is_error, "{}", out.content);
    until("t2 in review", || {
        h.sup.task_state(TaskId(2)) == Some(TaskState::Review)
    })
    .await;
    assert_eq!(status(&h, "t2").await["elapsed_s"], 100);
}

/// A harness whose reload runs `during(n)` on its `n`th call (from 1; call 1 is `start`'s
/// baseline, PR #46) before returning the base policy as `edit` changes it; returns the
/// harness and the call count.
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
            if n == 2 {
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
    assert_eq!(*calls.lock().unwrap(), 3);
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
        |n, path| {
            if n > 1 {
                write_settings(path, &[&format!("Bash(cat f{n}.txt)")]);
            }
        },
        |_| {},
    )
    .await;
    write_settings(&settings(&h), &[]);
    let s = h.add_step("write done.txt").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("kept changing"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), None);
    // The lead is told, and nothing was rebuilt.
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_rebuild_failed\""), "{ev}");
    assert!(rebuilds(&h).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_tasks_tracks_the_latest_policy_check_even_for_cached_hashes() {
    let h = reloading(true, Limits::default()).await;
    let path = settings(&h);
    assert!(h.sup.accepting_tasks());

    std::fs::write(&path, "not json").unwrap();
    h.inbox.at_safe_point().await;
    assert!(!h.sup.accepting_tasks());

    // The old good files pass without rebuilding. Returning to the same bad
    // files reuses the refusal without emitting another event.
    std::fs::remove_file(&path).unwrap();
    assert!(!h.sup.accepting_tasks());
    assert!(h.inbox.at_safe_point().await.events.is_empty());
    assert!(h.sup.accepting_tasks());
    std::fs::write(&path, "not json").unwrap();
    assert!(h.inbox.at_safe_point().await.events.is_empty());
    assert!(!h.sup.accepting_tasks());
    assert!(rebuilds(&h).is_empty());

    write_settings(&path, &[]);
    h.inbox.at_safe_point().await;
    assert!(h.sup.accepting_tasks());
    assert_eq!(rebuilds(&h).len(), 1);
}

#[test]
fn an_older_policy_check_cannot_overwrite_a_newer_refusal_or_recovery() {
    use futures::FutureExt;
    use tokio::task::spawn_blocking;

    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let h = reloading(true, Limits::default()).await;
            let path = settings(&h);
            let mut accepting = Vec::new();
            for repaired in [false, true] {
                // Queue the first check's hash behind a barrier on the sole
                // blocking thread. Drain that queue without polling the check.
                let (resume, wait) = tokio::sync::oneshot::channel();
                spawn_blocking(move || wait.blocking_recv());
                let mut older = h.inbox.before_call();
                assert!((&mut older).now_or_never().is_none());
                resume.send(()).unwrap();
                spawn_blocking(|| ()).await.unwrap();

                if repaired {
                    std::fs::remove_file(&path).unwrap();
                } else {
                    std::fs::write(&path, "not json").unwrap();
                }
                h.inbox.before_call().await;
                assert_eq!(h.sup.accepting_tasks(), repaired);
                older.await;
                accepting.push(h.sup.accepting_tasks());
            }
            assert_eq!(accepting, [false, true]);
        });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_rebuild_refuses_admission_and_tells_the_lead() {
    let repo = Repo::new();
    let path = repo.fusor.join("settings.json");
    let base = repo.policy(true, &Opts::default().allow);
    let reload: ReloadPolicy = Arc::new(move || {
        if path.exists() {
            Err("settings.json: expected value at line 1 column 1".into())
        } else {
            Ok(base.clone())
        }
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
    std::fs::write(settings(&h), "not json").unwrap();
    // The lead's safe point finds the change, cannot rebuild, and says so once.
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_rebuild_failed\""), "{ev}");
    assert!(ev.contains("expected value"), "{ev}");
    // The reason is the user's file's error: it is inside an envelope.
    assert!(ev.contains("<untrusted-data id="), "{ev}");
    let point = h.inbox.at_safe_point().await;
    assert!(point.events.is_empty(), "{:?}", point.events);
    // No task is admitted until the files are fixed.
    let s = h.add_step("write done.txt").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("could not be rebuilt"),
        "{}",
        out.content
    );
    assert_eq!(h.sup.task_state(TaskId(1)), None);
    // Put back as it was, the files match the last good policy again.
    std::fs::remove_file(settings(&h)).unwrap();
    h.router.sidekick("t1", writes_done("did it"));
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(rebuilds(&h).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_keeps_the_sessions_mode_and_unattended() {
    // A rebuilt policy whose files change how the run approves is rebuilt anyway, with the
    // session's own mode and unattended flag pinned onto it (re-review m1).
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
        h.router.sidekick("t1", writes_done("did it"));
        let s = h.add_step("write done.txt").await;
        let out = h.start(&s, &done_brief()).await;
        assert!(!out.is_error, "{what}: {}", out.content);
        assert_eq!(rebuilds(&h).len(), 1, "{what}");
        let p = h.overlay.apply(&h.policy, None);
        assert_eq!(p.mode, h.policy.mode, "{what}");
        assert_eq!(p.unattended, h.policy.unattended, "{what}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_edit_does_not_stop_later_rebuilds() {
    let h = reloading(true, Limits::default()).await;
    // The files first change the default mode, then add a deny rule.
    let path = settings(&h);
    let write = |deny: &[&str]| {
        let v = json!({"permissions": {"defaultMode": "bypassPermissions", "deny": deny}});
        std::fs::write(&path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    };
    write(&[]);
    h.inbox.at_safe_point().await;
    write(&[&format!("Bash({SECRET})")]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    // The deny applies, and the session keeps its own mode.
    let p = h.overlay.apply(&h.policy, None);
    assert_eq!(p.mode, h.policy.mode);
    let input = json!({ "command": SECRET });
    let call = fusor_policy::ToolCall {
        tool: "Bash",
        input: &input,
        cwd: &h.repo.user,
    };
    assert!(matches!(
        fusor_policy::evaluate(&p, &call),
        fusor_protocol::Decision::Deny { .. }
    ));
    assert_eq!(rebuilds(&h).len(), 2);
}

/// Two Bash calls in one response: `sh ask.sh`, which asks, then [`SECRET`].
fn two_calls() -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    turn(
        vec![
            tool_use("b1", "Bash", json!({"command": "sh ask.sh"})),
            tool_use("b2", "Bash", json!({ "command": SECRET })),
        ],
        fusor_protocol::StopReason::ToolUse,
    )
}

/// Makes the scripted user add the deny rule for [`SECRET`] while its first ask is pending.
fn deny_while_asked(h: &H) {
    let path = settings(h);
    *h.approver.on_ask.lock().unwrap() = Some(Box::new(move |_| {
        if !path.exists() {
            write_settings(&path, &[&format!("Bash({SECRET})")]);
        }
    }));
}

/// The result of tool call `id` in `requests`, by its `tool_use_id`.
fn result_of(requests: &[fusor_provider::ModelRequest], id: &str) -> String {
    let last = requests.last().expect("a request");
    last.messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|b| {
            let v = serde_json::to_value(b).ok()?;
            (v["type"] == "tool_result" && v["tool_use_id"] == id).then(|| v.to_string())
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_applies_from_the_very_next_sidekick_call() {
    let h = reloading(true, Limits::default()).await;
    deny_while_asked(&h);
    h.router.sidekick(
        "t1",
        vec![
            two_calls(),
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
    let mut ev = events(&h).await;
    if !ev.contains("state=\"review\"") {
        ev.push_str(&events(&h).await);
    }
    assert!(ev.contains("task=\"t1\" state=\"review\""), "{ev}");
    // The second call of the same response ran under the deny added during the first.
    let reqs = h.router.sidekick_requests("t1");
    let second = result_of(&reqs[..2], "b2");
    assert!(second.contains("permission denied"), "{second}");
    assert!(!result_of(&reqs[..2], "b1").contains("permission denied"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_applies_from_the_very_next_lead_call() {
    let h = reloading(true, Limits::default()).await;
    deny_while_asked(&h);
    let lead = h.router.lead_script(vec![two_calls(), end("done")]);
    let out = h.run_lead("go").await;
    assert!(
        matches!(out, fusor_agent::TurnOutcome::Completed { .. }),
        "{out:?}"
    );
    let reqs = lead.requests();
    let second = result_of(&reqs[..2], "b2");
    assert!(second.contains("permission denied"), "{second}");
    assert!(!result_of(&reqs[..2], "b1").contains("permission denied"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_whose_policy_cannot_be_rebuilt_is_cancelled() {
    let h = reloading(true, Limits::default()).await;
    h.router
        .sidekick("t1", vec![blocked("r1", "how?"), bash("b1", SECRET)]);
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    // t1's sidekick policy cannot be built from the rebuilt base (re-review m2).
    h.sup.set_worker_policy_fault(Some(TaskId(1)));
    write_settings(&settings(&h), &[]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert!(ev.contains("t1 is cancelled"), "{ev}");
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    // Its session's overlay denies everything, so nothing runs under the old policy.
    let p = h.sup.task_policy_for_tests(TaskId(1)).expect("an overlay");
    for (tool, input) in [
        ("Bash", json!({"command": "true"})),
        ("Read", json!({"file_path": "README.md"})),
        ("Report", report("x")),
    ] {
        let call = fusor_policy::ToolCall {
            tool,
            input: &input,
            cwd: &h.task_dir(1).join("work"),
        };
        assert!(
            matches!(
                fusor_policy::evaluate(&p, &call),
                fusor_protocol::Decision::Deny { .. }
            ),
            "{tool}"
        );
    }
    // The error is journalled.
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Reconciled { report } if report.contains("t1") && report.contains("policy")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_that_fails_while_the_files_change_is_tried_again() {
    // The first reload reads the file half written and fails; the file is whole by the time
    // it is hashed again, so the rebuild is tried again rather than failed.
    let repo = Repo::new();
    let base = repo.policy(true, &Opts::default().allow);
    let path = repo.fusor.join("settings.json");
    let calls = Arc::new(Mutex::new(0));
    let c = calls.clone();
    let reload: ReloadPolicy = Arc::new(move || {
        let n = {
            let mut c = c.lock().unwrap();
            *c += 1;
            *c
        };
        if n == 2 {
            write_settings(&path, &["Bash(cat whole.txt)"]);
            return Err("EOF while parsing a value at line 1 column 0".into());
        }
        Ok(base.clone())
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
    write_settings(&settings(&h), &[]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert!(!ev.contains("policy_rebuild_failed"), "{ev}");
    assert_eq!(*calls.lock().unwrap(), 3);
    assert_eq!(rebuilds(&h).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekicks_rebuild_cancels_another_drivers_task() {
    let h = reloading(true, Limits::default()).await;
    h.router.sidekick("t1", vec![blocked("r1", "how?")]);
    let s1 = h.add_step("step one").await;
    assert!(!h.start(&s1, &done_brief()).await.is_error);
    let ev = events(&h).await;
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    // t1's driver generation differs from t2's, and its policy cannot be rebuilt: t2's
    // driver, whose call finds the change, must still cancel it.
    h.sup.bump_generation(TaskId(1));
    h.sup.set_worker_policy_fault(Some(TaskId(1)));
    h.router.sidekick("t2", writes_done("did it"));
    let path = settings(&h);
    h.router.before("t2", 1, move || write_settings(&path, &[]));
    let s2 = h.add_step("step two").await;
    assert!(!h.start(&s2, &done_brief()).await.is_error);
    until("t2 in review", || {
        h.sup.task_state(TaskId(2)) == Some(TaskState::Review)
    })
    .await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    // The journal says so only once the cancel took.
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Reconciled { report } if report.starts_with("t1 policy rebuild")
            && report.ends_with("so it is cancelled")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_rebuild_is_reported_once() {
    // Every try of the first rebuild finds the files changed again; then they settle.
    let (h, calls) = reload_hook(
        |n, path| {
            if (2..=4).contains(&n) {
                write_settings(path, &[&format!("Bash(cat f{n}.txt)")]);
            }
        },
        |_| {},
    )
    .await;
    write_settings(&settings(&h), &[]);
    let s = h.add_step("write done.txt").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(*calls.lock().unwrap(), 4);
    // The failure is kept for the files as the rebuild last read them: the next check
    // neither rebuilds nor reports again.
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert_eq!(
        ev.matches("kind=\"policy_rebuild_failed\"").count(),
        1,
        "{ev}"
    );
    assert!(!ev.contains("kind=\"policy_changed\""), "{ev}");
    let point = h.inbox.at_safe_point().await;
    assert!(point.events.is_empty(), "{:?}", point.events);
    assert_eq!(*calls.lock().unwrap(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn start_builds_the_baseline_from_the_files_it_hashes() {
    // The policy handed to the supervisor was built before the settings gained a deny rule
    // (an edit while start waited for the landing lock and the snapshot); start must rebuild
    // from the files it hashes rather than trust it (PR #46, Greptile PRRT_kwDOVnmkic63U0sU).
    let repo = Repo::new();
    write_settings(
        &repo.fusor.join("settings.json"),
        &[&format!("Bash({SECRET})")],
    );
    let o = live_opts(true);
    let stale = repo.policy(true, &o.allow);
    let reload = reload_from(stale.clone(), repo.fusor.clone(), repo.user.clone());
    let h = H::try_new(
        repo,
        Opts {
            reload_policy: Some(reload),
            ..o
        },
    )
    .await
    .unwrap();
    h.router.sidekick(
        "t1",
        vec![
            bash("b1", SECRET),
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
    assert!(request(&h, "t1", 1).contains("permission denied"));
    // The lead's next call is under it too.
    let p = h.overlay.apply(&h.policy, None);
    let input = json!({ "command": SECRET });
    let call = fusor_policy::ToolCall {
        tool: "Bash",
        input: &input,
        cwd: &h.repo.user,
    };
    assert!(matches!(
        fusor_policy::evaluate(&p, &call),
        fusor_protocol::Decision::Deny { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn start_fails_closed_when_the_baseline_cannot_be_built() {
    let repo = Repo::new();
    let reload: ReloadPolicy = Arc::new(|| Err("settings.json: expected value".into()));
    let err = H::try_new(
        repo,
        Opts {
            reload_policy: Some(reload),
            ..Opts::default()
        },
    )
    .await
    .err()
    .expect("start refused");
    assert!(err.to_string().contains("expected value"), "{err}");
}

// ---- a lasting grant's scope (Ruling T10) ----

/// A sidekick that runs `make --version`, which the policy asks about, writes `done.txt` and
/// reports Done.
fn echoes(id: &str) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    vec![
        call(
            &format!("{id}b"),
            "Bash",
            json!({"command": "make --version"}),
        ),
        call(
            &format!("{id}w"),
            "Write",
            json!({"file_path": "done.txt", "content": "done\n"}),
        ),
        call(&format!("{id}r"), "Report", report("ran it")),
    ]
}

/// Runs one Edit task on its own step to its result.
async fn run_edit(h: &H) {
    let s = h.add_step("the step").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    h.next_events().await.expect("a result event");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_grant_for_the_session_reaches_the_lead_and_later_tasks() {
    let approver = Scripted::answering(Answer::YesRule {
        scope: fusor_policy::GrantScope::Session,
    });
    let h = H::new(Opts {
        approver: Some(approver.clone()),
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", echoes("a"));
    h.router.sidekick("t2", echoes("b"));
    run_edit(&h).await;
    // The grant is the session's: the lead's overlay holds it.
    let grants = h.overlay.grants();
    assert!(
        grants
            .iter()
            .any(|(_, s)| *s == fusor_policy::GrantScope::Session),
        "{grants:?}"
    );
    // A later task runs the same command unasked.
    run_edit(&h).await;
    let asked: Vec<String> = approver
        .asked()
        .iter()
        .map(|r| r.input["command"].as_str().unwrap_or("").to_owned())
        .collect();
    assert_eq!(asked, ["make --version"], "{asked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_grant_for_its_task_stays_with_the_task() {
    let approver = Scripted::answering(Answer::YesRule {
        scope: fusor_policy::GrantScope::Task(TaskId(1)),
    });
    let h = H::new(Opts {
        approver: Some(approver.clone()),
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", echoes("a"));
    h.router.sidekick("t2", echoes("b"));
    run_edit(&h).await;
    assert!(h.overlay.grants().is_empty());
    run_edit(&h).await;
    assert_eq!(approver.asked().len(), 2);
}

/// `/permissions` (Ruling T11): the switch is journalled, the lead's next call and tasks
/// started afterwards run under the new mode, and a policy rebuild keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn permissions_switch_is_journalled_and_pinned() {
    let h = reloading(true, Limits::default()).await;
    assert_eq!(h.sup.mode(), PermissionMode::Default);
    h.sup.set_mode(PermissionMode::AcceptEdits);
    assert!(
        h.journal().contains(&JournalEntry::ModeChanged {
            mode: "acceptEdits".into()
        }),
        "{:?}",
        h.journal()
    );
    assert_eq!(h.sup.mode(), PermissionMode::AcceptEdits);
    // The lead's next call.
    assert_eq!(
        h.overlay.apply(&h.policy, None).mode,
        PermissionMode::AcceptEdits
    );
    // A policy file changes: the rebuild pins the mode the person chose.
    write_settings(&settings(&h), &[&format!("Bash({SECRET})")]);
    let point = h.inbox.at_safe_point().await;
    let ev: String = point.events.iter().map(|e| e.text.clone()).collect();
    assert!(ev.contains("kind=\"policy_changed\""), "{ev}");
    assert_eq!(rebuilds(&h).len(), 1);
    assert_eq!(h.sup.mode(), PermissionMode::AcceptEdits);
    assert_eq!(
        h.overlay.apply(&h.policy, None).mode,
        PermissionMode::AcceptEdits
    );
}

#[test]
fn a_mode_switch_during_a_reload_survives_it() {
    // Hold the only blocking thread just before the rebuild queues its final
    // file hash. The reload must then yield at that await.
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (h, _) = reload_hook(
                move |n, _| {
                    if n == 2 {
                        let (resume, wait) = tokio::sync::oneshot::channel();
                        tokio::task::spawn_blocking(move || wait.blocking_recv());
                        tx.send(resume).unwrap();
                    }
                },
                |_| {},
            )
            .await;
            write_settings(&settings(&h), &[]);
            let mut reload = h.inbox.before_call();
            let resume = tokio::select! {
                _ = &mut reload => panic!("reload finished before the mode switch"),
                resume = rx.recv() => resume.unwrap(),
            };
            h.sup.set_mode(PermissionMode::Plan);
            resume.send(()).unwrap();
            reload.await;

            assert_eq!(rebuilds(&h).len(), 1);
            assert!(h.journal().contains(&JournalEntry::ModeChanged {
                mode: "plan".into()
            }));
            assert_eq!(h.sup.mode(), PermissionMode::Plan);
            assert_eq!(h.overlay.apply(&h.policy, None).mode, PermissionMode::Plan);
        });
}

#[tokio::test]
async fn a_stricter_switch_applies_when_the_journal_cannot_be_written() {
    let h = H::new(Opts::default()).await;
    assert_eq!(
        h.sup.set_mode(PermissionMode::AcceptEdits),
        ModeSwitch::Saved
    );
    assert_eq!(h.sup.mode(), PermissionMode::AcceptEdits);
    h.sup
        .stop_for_tests("writing the journal failed: disk full");
    assert_eq!(h.sup.set_mode(PermissionMode::Plan), ModeSwitch::Unsaved);
    assert_eq!(h.sup.mode(), PermissionMode::Plan);
    assert_eq!(h.overlay.apply(&h.policy, None).mode, PermissionMode::Plan);
}

#[tokio::test]
async fn a_stopped_supervisor_cannot_apply_an_unrecorded_mode() {
    let h = H::new(Opts::default()).await;
    h.sup.stop_for_tests("journal failed");
    assert_eq!(
        h.sup.set_mode(PermissionMode::AcceptEdits),
        ModeSwitch::Refused
    );
    assert_eq!(h.sup.mode(), PermissionMode::Default);
    assert_eq!(
        h.overlay.apply(&h.policy, None).mode,
        PermissionMode::Default
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_task_keeps_its_mode_across_a_reload() {
    let h = reloading(true, Limits::default()).await;
    assert_eq!(h.sup.mode(), PermissionMode::Default);
    h.router
        .sidekick("t1", vec![bash("b1", SECRET), blocked("r1", "denied")]);
    // Switch while the first request is in flight, then change the policy file
    // so the sidekick reloads it before its first tool call.
    let sup = h.sup.clone();
    let path = settings(&h);
    h.router.before("t1", 1, move || {
        sup.set_mode(PermissionMode::AcceptEdits);
        write_settings(&path, &[&format!("Bash({SECRET})")]);
    });
    let s = h.add_step("the step").await;
    assert!(!h.start(&s, &done_brief()).await.is_error);
    let mut ev = events(&h).await;
    if !ev.contains("state=\"lead_decision\"") {
        ev.push_str(&events(&h).await);
    }
    assert!(ev.contains("task=\"t1\" state=\"lead_decision\""), "{ev}");
    assert_eq!(rebuilds(&h).len(), 1);
    assert!(request(&h, "t1", 1).contains("permission denied"));
    assert_eq!(h.sup.mode(), PermissionMode::AcceptEdits);
    let task = h.sup.task_policy_for_tests(TaskId(1)).unwrap();
    assert_eq!(task.mode, PermissionMode::Default);
}

/// Refuse each question after the scripted answers.
async fn grant_script(answers: impl IntoIterator<Item = Answer>) -> H {
    use std::os::unix::fs::PermissionsExt;

    // Exercise Bash and the grant without starting the host toolchain.
    let repo = Repo::new();
    let cargo = repo.home.join("cargo");
    std::fs::write(&cargo, "#!/bin/sh\necho checked \"$@\"\n").unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", repo.home.display(), std::env::var("PATH").unwrap());
    let approver = Scripted::answering(Answer::No { comment: None });
    approver
        .script
        .lock()
        .unwrap()
        .extend(answers.into_iter().map(|answer| Answered {
            answer,
            source: AnswerSource::User,
        }));
    H::try_new(
        repo,
        Opts {
            parent_env: [("PATH".into(), path)].into(),
            approver: Some(approver),
            ..Opts::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_lead_can_benefit_from_a_grant_outside_the_task() {
    use fusor_policy::{ToolCall, evaluate};
    use fusor_protocol::Decision;

    let h = grant_script([Answer::YesRule {
        scope: GrantScope::Session,
    }])
    .await;
    let line = format!(
        "cargo test --manifest-path {}/demo/Cargo.toml",
        h.repo.home.display()
    );
    let call = ToolCall {
        tool: "Bash",
        input: &json!({"command":line}),
        cwd: &h.repo.user,
    };
    assert!(matches!(evaluate(&h.policy, &call), Decision::Ask { .. }));
    h.router.sidekick(
        "t1",
        vec![
            bash("first", &line),
            bash("again", &line),
            blocked("r", "done"),
        ],
    );
    run_edit(&h).await;
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 2);
    assert!(request(&h, "t1", 1).contains(&line.replace("cargo", "checked")));
    assert_eq!(asked[0].reason, asked[1].reason);
    assert_eq!(
        evaluate(&h.overlay.apply(&h.policy, None), &call),
        Decision::Allow
    );
    assert_eq!(h.overlay.grants().len(), 1);
    assert_eq!(asked[1].details.coverage, ApprovalCoverage::None);
    assert!(asked[0].details.session_only);
    assert_eq!(
        asked[0].details.coverage,
        ApprovalCoverage::LeadOnly { stripped: false }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_grant_can_leave_only_the_leads_question_to_stop() {
    let h = grant_script([
        Answer::No { comment: None },
        Answer::YesRule {
            scope: GrantScope::Task(TaskId(1)),
        },
    ])
    .await;
    let line = "make --version && cargo test --manifest-path /tmp/demo/Cargo.toml";
    h.router.sidekick(
        "t1",
        vec![
            bash("both", line),
            bash("grant", "make --version"),
            bash("session", line),
            bash("stripped", &format!("timeout 10 {line}")),
            blocked("r", "done"),
        ],
    );
    run_edit(&h).await;
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 4);
    assert_eq!(asked[0].details.coverage, ApprovalCoverage::Unnamed);
    assert!(!asked[0].details.session_only);
    for (req, stripped) in asked[2..].iter().zip([false, true]) {
        assert!(req.details.session_only);
        assert_eq!(
            req.details.coverage,
            ApprovalCoverage::LeadOnly { stripped }
        );
    }
    assert!(h.overlay.grants().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_task_cannot_speak_for_a_lead_who_now_bypasses_questions() {
    let h = grant_script([]).await;
    let sup = h.sup.clone();
    h.router.before("t1", 1, move || {
        sup.set_mode(PermissionMode::BypassPermissions);
    });
    h.router.sidekick(
        "t1",
        vec![
            bash("outside", "cargo test --manifest-path /tmp/demo/Cargo.toml"),
            bash("partial", "make lint && git push"),
            bash("wrapper", "timeout 10 make lint"),
            blocked("r", "done"),
        ],
    );
    run_edit(&h).await;
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0].details.coverage, ApprovalCoverage::None);
    assert_eq!(asked[1].details.coverage, ApprovalCoverage::Unnamed);
    assert_eq!(asked[2].details.coverage, ApprovalCoverage::Stripped);
    assert!(h.overlay.grants().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sidekick_card_predicts_the_scope_of_the_repeated_command() {
    use fusor_policy::GrantScope;
    for (scope, expected) in [(GrantScope::Task(TaskId(1)), 2), (GrantScope::Session, 1)] {
        let approver = Scripted::answering(Answer::YesRule { scope });
        let h = H::new(Opts {
            approver: Some(approver.clone()),
            ..Opts::default()
        })
        .await;
        let mut first = echoes("a");
        first.insert(
            1,
            call("again", "Bash", json!({"command": "make --version"})),
        );
        h.router.sidekick("t1", first);
        h.router.sidekick("t2", echoes("b"));
        run_edit(&h).await;
        let asked = approver.asked();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].details.private_copy);
        assert_eq!(asked[0].details.name, "make");
        assert_eq!(
            asked[0].details.coverage,
            fusor_agent::ApprovalCoverage::All
        );
        run_edit(&h).await;
        assert_eq!(approver.asked().len(), expected);
    }
}
