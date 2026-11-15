//! The attended done-when scenario at library level (Task 20): a lead session, driven by a
//! scripted model, delegates one edit on a repo with no allow rules, and the scripted user
//! is asked exactly what the design says it is asked, no more.

mod common;

use std::fs;
use std::sync::Arc;

use common::sup::*;
use fusor_agent::Asker;
use fusor_policy::PermissionMode;
use fusor_protocol::journal::{JournalEntry, LandingId};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_supervisor::landing::LandingState;
use fusor_supervisor::{ReloadPolicy, Supervisor};
use serde_json::json;

/// A started harness over `repo` with no allow rules, its policy in `mode`.
async fn harness(repo: Repo, mode: PermissionMode) -> H {
    let mut o = Opts {
        allow: vec![],
        ..Opts::default()
    };
    let router = Router::new(vec![]);
    let approver = Scripted::yes();
    let lead = repo.lead(true, false);
    let (mut d, nonces, stored, meter, overlay, mut policy, cancel, clock) =
        deps(&repo, &mut o, &router, &approver, &lead);
    policy.mode = mode;
    d.base_policy = policy.clone();
    let p = policy.clone();
    d.reload_policy = Arc::new(move || Ok(p.clone())) as ReloadPolicy;
    let fusorignore = d.fusorignore.clone();
    let (sup, inbox) = Supervisor::start(d).await.unwrap();
    H {
        repo,
        sup,
        inbox,
        router,
        approver,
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

/// The journal entry kinds the scenario's order is judged on, in journal order.
fn milestones(j: &[JournalEntry]) -> Vec<&'static str> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::HumanMessage { .. } => Some("HumanMessage"),
            JournalEntry::Plan { .. } => Some("Plan"),
            JournalEntry::TaskClaimed { .. } => Some("TaskClaimed"),
            JournalEntry::MergeIntent { .. } => Some("MergeIntent"),
            JournalEntry::Merged { .. } => Some("Merged"),
            JournalEntry::LandingIntent { .. } => Some("LandingIntent"),
            JournalEntry::Landed { .. } => Some("Landed"),
            _ => None,
        })
        .collect()
}

const PROMPT: &str = "change a.txt so check.sh passes";

async fn attended_delegation(mode: PermissionMode) {
    // A fixture repo with no permission settings at all: no allow rule, and no sandbox
    // (none exists in M1).
    let repo = Repo::with(&[("a.txt", "one\n"), ("check.sh", "grep -q EDITED a.txt\n")]);
    assert!(!repo.home.join(".claude").exists());
    assert!(!repo.user.join(".claude").exists());
    // The index baseline is read before the supervisor starts, so a write during start shows.
    let index = repo.user.join(".git/index");
    let (index_bytes, index_mtime) = (
        fs::read(&index).unwrap(),
        fs::metadata(&index).unwrap().modified().unwrap(),
    );
    let h = harness(repo, mode).await;
    let b = common::brief(&["a.txt"], &["sh check.sh"], false);
    h.router.sidekick(
        "t1",
        vec![
            call("k1", "Read", json!({"file_path": "a.txt"})),
            call(
                "k2",
                "Edit",
                json!({"file_path": "a.txt", "old_string": "one", "new_string": "EDITED"}),
            ),
            call("k3", "Bash", json!({"command": "sh check.sh"})),
            call("k4", "Report", report("edited a.txt")),
        ],
    );
    let lead = h.router.lead_script(vec![
        call("l1", "Plan", json!({"action": "add", "text": "edit a.txt"})),
        call(
            "l2",
            "Delegate",
            json!({"action": "start", "step": "s1", "brief": serde_json::to_value(&b).unwrap()}),
        ),
        end("waiting for t1"),
        call(
            "l3",
            "TaskReview",
            json!({"action": "accept", "task": "t1"}),
        ),
        end("waiting for the merge"),
        end("done"),
        end("done"),
        end("done"),
    ]);
    h.sup.record_human_message(PROMPT);
    h.run_lead(PROMPT).await;

    // Every tool result the lead got is a success.
    for r in lead.requests() {
        for m in &r.messages {
            for c in &m.content {
                if let fusor_protocol::ContentBlock::ToolResult {
                    is_error, content, ..
                } = c
                {
                    assert!(!is_error, "{mode:?}: {content:?}");
                }
            }
        }
    }
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    let l = h.sup.landings().list();
    assert_eq!(l.len(), 1, "{mode:?}: {l:?}");
    assert_eq!(l[0].id, LandingId(1));
    assert_eq!(l[0].state, LandingState::Landed, "{mode:?}");

    // The user was asked exactly twice: the acceptance command at Delegate start, by the
    // lead, and the sidekick's Bash of the same command, naming t1. Nothing for Plan,
    // Delegate itself, TaskReview, Report or the Edit in work/.
    let asked = h.approver.asked();
    let got: Vec<(String, String, Asker)> = asked
        .iter()
        .map(|r| {
            (
                r.tool.clone(),
                r.input["command"].as_str().unwrap_or("").to_owned(),
                r.asker.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("Bash".into(), "sh check.sh".into(), Asker::Lead),
            (
                "Bash".into(),
                "sh check.sh".into(),
                Asker::Sidekick {
                    task: TaskId(1),
                    model: MODEL.into()
                }
            ),
        ],
        "{mode:?}: {asked:#?}"
    );

    // The edit is in the user's tree, and the user's index is untouched.
    assert_eq!(
        fs::read(h.repo.user.join("a.txt")).unwrap(),
        b"EDITED\n",
        "{mode:?}"
    );
    assert_eq!(fs::read(&index).unwrap(), index_bytes, "{mode:?}");
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        index_mtime,
        "{mode:?}"
    );

    assert_eq!(
        milestones(&h.journal()),
        vec![
            "HumanMessage",
            "Plan",
            "TaskClaimed",
            "MergeIntent",
            "Merged",
            "LandingIntent",
            "Landed"
        ],
        "{mode:?}"
    );
    h.cancel.cancel();
}

#[tokio::test(flavor = "multi_thread")]
async fn attended_delegation_on_a_repo_with_no_allow_rules() {
    attended_delegation(PermissionMode::Default).await;
    attended_delegation(PermissionMode::Auto).await;
}
