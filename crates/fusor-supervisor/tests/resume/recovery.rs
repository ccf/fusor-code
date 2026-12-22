//! Recovery of an unfinished setup can itself fail, and must be tried again
//! whenever the lead sends the task back to its setup.

use super::*;
use fusor_git::fusorignore;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

// A folder whose contents cannot be removed until its mode is restored.
fn block_removal(h: &H) -> PathBuf {
    let stuck = h.task_dir(1).join("work/stuck");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("file"), "left over").unwrap();
    fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
    stuck
}

fn unblock(stuck: &PathBuf) {
    fs::set_permissions(stuck, fs::Permissions::from_mode(0o700)).unwrap();
}

async fn answer_to_review(h: &H) {
    h.router.sidekick("t1", writes_done("ready"));
    let out = h
        .tool(
            "TaskReview",
            json!({"action":"answer","task":"t1","text":"try again"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    // The restart's own notice can come first.
    loop {
        let events = h.next_events().await.unwrap();
        let state = h.sup.task_state(TaskId(1));
        if events.iter().any(|e| e.text.contains("state=\"review\"")) {
            assert_eq!(state, Some(S::Review), "{events:?}");
            break;
        }
    }
    setup::finish_edit(h).await;
}

#[tokio::test]
async fn an_answer_retries_a_cleanup_that_failed() {
    for (marked, restart) in [(false, false), (false, true), (true, false), (true, true)] {
        let h = H::new(Opts::default()).await;
        let (_, mark) = setup::interrupted(&h, setup::Stop::Checkout).await;
        if marked {
            append(&h, mark.unwrap());
        }
        let stuck = block_removal(&h);
        let mut h = reopen(h).await;
        h.until_state_within(1, S::LeadDecision, 60).await;
        assert!(stuck.join("file").exists());
        // An answer while the cause remains fails again, and is not the last try.
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"answer","task":"t1","text":"try again"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        h.until_state_within(1, S::LeadDecision, 60).await;
        assert!(stuck.join("file").exists());
        if restart {
            h = reopen(h).await;
            h.until_state_within(1, S::LeadDecision, 60).await;
        }
        assert!(h.router.sidekick_requests("t1").is_empty());
        unblock(&stuck);
        answer_to_review(&h).await;
    }
}

#[tokio::test]
async fn an_answer_clears_leftovers_an_earlier_version_recorded_as_a_failed_setup() {
    for private in [false, true] {
        let h = if private {
            H::folder(Opts::default(), false).await
        } else {
            H::new(Opts::default()).await
        };
        setup::interrupted(&h, setup::Stop::Checkout).await;
        moved(&h, 1, S::Setup, S::LeadDecision, "SetupFailed");
        let h = reopen(h).await;
        h.until_state_within(1, S::LeadDecision, 60).await;
        answer_to_review(&h).await;
    }
}

#[tokio::test]
async fn a_checkout_process_still_writing_does_not_defeat_the_cleanup() {
    let h = H::new(Opts::default()).await;
    setup::interrupted(&h, setup::Stop::Checkout).await;
    // Like the git of a killed Fusor: its folder is work/, and it goes on
    // creating files there. It ends once that folder is gone.
    let mut writer = Command::new("/bin/sh")
        .args([
            "-c",
            "n=0; while :; do n=$(( (n + 1) % 200 )); : > late$n || exit; done",
        ])
        .current_dir(h.task_dir(1).join("work"))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    h.router.sidekick("t1", writes_done("ready"));
    let h = reopen(h).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = writer.kill();
    writer.wait().unwrap();
    let events = h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Review), "{events:?}");
    setup::finish_edit(&h).await;
}

// The marker and SetupDone are synced, but a power loss can still drop files
// of the checkout that were not yet written back.
#[tokio::test]
async fn a_recorded_checkout_that_lost_files_is_rebuilt_before_its_first_run() {
    for lost in ["missing", "empty"] {
        let h = H::new(Opts::default()).await;
        let (_, mark) = setup::interrupted(&h, setup::Stop::Checkout).await;
        append(&h, mark.unwrap());
        moved(&h, 1, S::Setup, S::Queued, "SetupDone");
        let readme = h.task_dir(1).join("work/README.md");
        if lost == "missing" {
            fs::remove_file(&readme).unwrap();
        } else {
            fs::write(&readme, "").unwrap();
        }
        let h = setup::resume_to_review(h).await;
        assert_eq!(fs::read_to_string(&readme).unwrap(), "hello\n");
        setup::finish_edit(&h).await;
    }
}

#[tokio::test]
async fn stale_ref_locks_in_a_folders_history_do_not_block_the_checkout() {
    for pinned in [true, false] {
        let h = H::folder(Opts::default(), false).await;
        let (pin, _) = setup::interrupted(&h, setup::Stop::Checkout).await;
        let filtered = fusorignore::filtered_pin(&pin);
        for name in [&filtered, &pin] {
            if !pinned {
                h.repo.harness.unpin(name).unwrap();
            }
            init::plant_lock(&h, name);
        }
        let h = setup::resume_to_review(h).await;
        setup::finish_edit(&h).await;
    }
}

async fn review(h: &H, action: &str) -> ToolOutput {
    h.tool("TaskReview", json!({"action": action, "task": "t1"}))
        .await
}

async fn refuses_take_over(h: &H) {
    let out = review(h, "take_over").await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content
            .contains("answer to set it up again, or rebrief"),
        "{}",
        out.content
    );
    let (_, valid) = out.content.split_once("valid actions: ").unwrap();
    assert!(!valid.contains("take_over"), "{valid}");
    for action in ["answer", "rebrief", "give_up"] {
        assert!(valid.contains(action), "{valid}");
    }
    assert_eq!(h.sup.task_state(TaskId(1)), Some(S::LeadDecision));
}

#[tokio::test]
async fn a_partial_checkout_cannot_be_taken_over() {
    for older in [false, true] {
        let h = H::new(Opts::default()).await;
        // The kill came before README.md was written into work/.
        setup::interrupted(&h, setup::Stop::BasePin).await;
        let stuck = (!older).then(|| block_removal(&h));
        if older {
            moved(&h, 1, S::Setup, S::LeadDecision, "SetupFailed");
        }
        let mut h = reopen(h).await;
        for _ in 0..2 {
            h.until_state_within(1, S::LeadDecision, 60).await;
            let work = h.task_dir(1).join("work");
            assert!(work.is_dir() && !work.join("README.md").exists());
            refuses_take_over(&h).await;
            h = reopen(h).await;
        }
        h.until_state_within(1, S::LeadDecision, 60).await;
        if let Some(stuck) = stuck {
            unblock(&stuck);
        }
        answer_to_review(&h).await;
    }
}

// An earlier version allowed the take_over, so its journal still has to load.
#[tokio::test]
async fn an_earlier_takeover_of_a_partial_checkout_loads_but_never_captures_it() {
    for state in [S::Takeover, S::TakeoverGates] {
        let h = H::new(Opts::default()).await;
        setup::interrupted(&h, setup::Stop::BasePin).await;
        moved(&h, 1, S::Setup, S::LeadDecision, "SetupFailed");
        moved(&h, 1, S::LeadDecision, S::Takeover, "TakeOver");
        if state == S::TakeoverGates {
            moved(&h, 1, S::Takeover, state, "TakeoverDone");
        }
        let edit = h.task_dir(1).join("work/done.txt");
        fs::write(&edit, "done\n").unwrap();
        let tip = h.repo.harness.resolve(h.sup.integration_ref()).unwrap();
        let h = reopen(h).await;
        if state == S::TakeoverGates {
            let events = h.next_events().await.unwrap();
            assert!(
                events.iter().any(|e| e.text.contains("was never set up")),
                "{events:?}"
            );
        }
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        let out = review(&h, "finish_takeover").await;
        assert!(out.is_error, "{}", out.content);
        assert!(out.content.contains("was never set up"), "{}", out.content);
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        let captures = format!("refs/fusor/capture/{}/", h.lead_id());
        assert!(h.repo.harness.for_each_ref(&captures).unwrap().is_empty());
        let out = review(&h, "give_up").await;
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Abandoned));
        assert_eq!(fs::read_to_string(&edit).unwrap(), "done\n");
        assert_eq!(
            h.repo.harness.resolve(h.sup.integration_ref()).unwrap(),
            tip
        );
    }
}

// Once a sidekick has run, the failed setup before it no longer matters.
#[tokio::test]
async fn a_task_whose_setup_was_retried_can_be_taken_over_after_its_sidekick_ran() {
    for (reported, restart) in [
        (S::LeadDecision, false),
        (S::LeadDecision, true),
        (S::Review, false),
        (S::Review, true),
    ] {
        let h = H::new(Opts::default()).await;
        setup::interrupted(&h, setup::Stop::BasePin).await;
        moved(&h, 1, S::Setup, S::LeadDecision, "SetupFailed");
        let mut h = reopen(h).await;
        h.until_state_within(1, S::LeadDecision, 60).await;
        let blocked = json!({
            "claimed_status": "blocked", "findings": [], "open_questions": ["when?"], "notes": "stuck"
        });
        let script = if reported == S::Review {
            writes_done("ready")
        } else {
            vec![call("r", "Report", blocked)]
        };
        h.router.sidekick("t1", script);
        let out = h
            .tool(
                "TaskReview",
                json!({"action":"answer","task":"t1","text":"try again"}),
            )
            .await;
        assert!(!out.is_error, "{}", out.content);
        until(|| {
            h.journal()
                .iter()
                .any(|e| matches!(e, J::TaskResult { .. }))
        })
        .await;
        h.until_state_within(1, reported, 60).await;
        until(|| !h.sup.task_holds_slot(TaskId(1))).await;
        let out = review(&h, "take_over").await;
        assert!(!out.is_error, "{}", out.content);
        if restart {
            h = reopen(h).await;
            assert_eq!(h.sup.task_state(TaskId(1)), Some(S::Takeover));
        }
        let tip = || {
            let name = h.sup.integration_ref();
            h.repo.harness.resolve(name).unwrap().unwrap()
        };
        let base = tip();
        fs::write(h.task_dir(1).join("work/done.txt"), "done\n").unwrap();
        let out = review(&h, "finish_takeover").await;
        assert!(!out.is_error, "{}", out.content);
        h.until_state_within(1, S::Merged, 60).await;
        let changes = h.repo.harness.diff_tree(&base, &tip()).unwrap();
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(changes[0].path, std::path::Path::new("done.txt"));
    }
}
