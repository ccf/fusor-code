//! Landing end to end (Task 18): merged work moving from the integration branch into the
//! user's tree at the lead's safe points, the holds, Tree moved and the other held states,
//! the lead's `Landing` tool, and revert, with fake providers, a fixture repo and a scripted
//! user.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::git;
use common::sup::*;
use fusor_git::LandingLock;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandMode, LandingId, LandingKind};
use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, StepId, TaskBrief, TaskId, TaskState};
use fusor_supervisor::landing::{
    LandingOutcome, LandingState, Resolution, Resolver, RevertOutcome, WriteFault, revert,
};
use fusor_supervisor::queue::MergedEntry;
use fusor_supervisor::{IdleHook, Limits, Supervisor};
use serde_json::{Value, json};
use tokio::sync::Notify;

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

/// A sidekick script writing each `(path, content)` (reading `f.txt` first, as an overwrite
/// needs), running each Bash command, then reporting Done.
fn script(
    files: &[(&str, &str)],
    bash: &[&str],
) -> Vec<Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError>> {
    let mut s = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        if *p == "f.txt" {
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
    s.push(call("r1", "Report", report("done")));
    s
}

/// Starts `task` (`t<n>`) on a new step with `b`, its sidekick running `files` and `bash`,
/// accepts it and waits until it has merged. Returns the step.
async fn merge_with(
    h: &H,
    task: &str,
    files: &[(&str, &str)],
    bash: &[&str],
    b: &TaskBrief,
) -> String {
    h.router.sidekick(task, script(files, bash));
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
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": task}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(n, TaskState::Merged, 90).await;
    // The merge's event is queued, and with it its landing made runnable, as the merge ends.
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    s
}

/// [`merge_with`] for files only, with a brief over them accepted by `test -f <first>`.
async fn merge(h: &H, task: &str, files: &[(&str, &str)]) -> String {
    let names: Vec<&str> = files.iter().map(|f| f.0).collect();
    let accept = format!("test -f {}", names[0]);
    merge_with(
        h,
        task,
        files,
        &[],
        &common::brief(&names, &[&accept], false),
    )
    .await
}

/// Every event queued for the lead so far, joined, after one safe point: landings run here.
async fn safe_point(h: &H) -> String {
    h.inbox
        .at_safe_point()
        .await
        .events
        .iter()
        .map(|e| e.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn user_file(h: &H, p: &str) -> Option<String> {
    fs::read_to_string(h.repo.user.join(p)).ok()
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

fn held(h: &H, id: u32) -> HoldReason {
    match state(h, id) {
        LandingState::Held(r) => r,
        other => panic!("L{id} is {other:?}"),
    }
}

/// Every terminal landing record for `id`, in order.
fn terminals(j: &[JournalEntry], id: u32) -> Vec<JournalEntry> {
    j.iter()
        .filter(|e| match e {
            JournalEntry::Landed { landing, .. }
            | JournalEntry::LandingHeld { landing, .. }
            | JournalEntry::LandingReverted { landing, .. } => *landing == LandingId(id),
            _ => false,
        })
        .cloned()
        .collect()
}

fn tip(h: &H) -> GitSha {
    h.repo
        .harness
        .resolve(h.sup.integration_ref())
        .unwrap()
        .unwrap()
}

fn blob_at(h: &H, commit: &GitSha, path: &str) -> Option<String> {
    h.repo
        .harness
        .ls_tree(commit)
        .unwrap()
        .into_iter()
        .find(|e| e.path == Path::new(path))
        .map(|e| String::from_utf8(h.repo.harness.read_blob(&e.sha).unwrap()).unwrap())
}

/// git in the user's repo.
fn ugit(h: &H, args: &[&str]) -> String {
    git(&h.repo.home, &h.repo.user, args)
}

/// The text inside the envelope(s) of `s`, and the text outside them.
fn split_envelopes(s: &str) -> (String, String) {
    let (mut inside, mut outside) = (String::new(), String::new());
    let mut rest = s;
    while let Some(i) = rest.find("<untrusted-data id=\"") {
        outside.push_str(&rest[..i]);
        let after = &rest[i..];
        let nonce = &after["<untrusted-data id=\"".len()..][..32];
        let close = format!("</untrusted-data id=\"{nonce}\">");
        let end = after.find(&close).expect("a matching closing tag");
        inside.push_str(&after[..end]);
        rest = &after[end + close.len()..];
    }
    outside.push_str(rest);
    (inside, outside)
}

/// A file of nine numbered lines, which edits two lines apart merge cleanly in.
const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

async fn with_lines(o: Opts) -> H {
    H::try_new(Repo::with(&[("f.txt", LINES)]), o)
        .await
        .unwrap()
}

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

/// The plan entries journalled, in order.
fn plan_entries(j: &[JournalEntry]) -> Vec<PlanEntry> {
    j.iter()
        .filter_map(|e| match e {
            JournalEntry::Plan { entry } => Some(entry.clone()),
            _ => None,
        })
        .collect()
}

// ---- landing at safe points ----

async fn identity_change_at_second_write(change: &str) {
    let h = H::folder(Opts::default(), change == "commit").await;
    merge(&h, "t1", &[("a.txt", "one\n"), ("b.txt", "two\n")]).await;
    let root = h.repo.user.clone();
    let home = h.repo.home.clone();
    let change_at_write = change.to_owned();
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::AtWrite(Arc::new(move |p| {
            if p == Path::new("b.txt") {
                assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");
                match change_at_write.as_str() {
                    "init" => {
                        git(&home, &root, &["init", "-q", "-b", "main"]);
                    }
                    "commit" => {
                        git(&home, &root, &["commit", "-qm", "first"]);
                    }
                    "rename" => fs::rename(&root, root.with_file_name("moved")).unwrap(),
                    _ => unreachable!(),
                }
            }
        }))));
    safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    let original = &h.repo.user;
    let moved = original.with_file_name("moved");
    let root = if change == "rename" { &moved } else { original };
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"one\n");
    assert!(!root.join("b.txt").exists());
    let journal = fusor_supervisor::landing::journal_landings(&h.journal()).unwrap();
    let info = &journal.landings[0];
    assert_eq!(info.landed, [PathBuf::from("a.txt")], "{info:?}");
    assert_eq!(info.state, LandingState::Held(held(&h, 1)));
    assert!(h.sup.run_report().private_history);
    let note = fusor_supervisor::landing::inspection_note(
        &h.lead.id().tag(),
        info,
        journal.private_history,
    )
    .unwrap();
    assert!(note.contains("Fusor already wrote 1 file."), "{note}");
    match change {
        "init" => fs::remove_dir_all(original.join(".git")).unwrap(),
        "commit" => {
            ugit(&h, &["update-ref", "-d", "refs/heads/main"]);
        }
        "rename" => fs::rename(moved, original).unwrap(),
        _ => unreachable!(),
    }
    assert_eq!(reopen(&h)[0].landed, info.landed);
    let out = revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    assert!(matches!(out, RevertOutcome::Reverted { restored, .. } if restored == info.landed));
    assert!(!original.join("a.txt").exists());
    assert!(!original.join("b.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn git_init_at_second_write_keeps_the_first_write_in_the_journal() {
    identity_change_at_second_write("init").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_commit_at_second_write_keeps_the_first_write_in_the_journal() {
    identity_change_at_second_write("commit").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_rename_at_second_write_keeps_the_first_write_in_the_journal() {
    identity_change_at_second_write("rename").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_folder_undo_interrupted_between_restores_finishes_once() {
    let h = H::folder(Opts::default(), false).await;
    merge(&h, "t1", &[("a.txt", "one\n"), ("b.txt", "two\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::AtWrite(Arc::new(|p| {
            assert_ne!(p, Path::new("b.txt"), "crash before second restore");
        }))));
    let result = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await;
    assert!(result.is_err());
    assert_eq!(reopen(&h)[0].state, LandingState::Interrupted);
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("two\n"));
    let after = tip(&h);
    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        h.lead.id(),
    )
    .unwrap();
    let settled = opened.settle_interrupted().await;
    assert_eq!(settled.len(), 1);
    let undo = settled[0].as_ref().unwrap();
    assert!(
        undo.revert && undo.moved.is_empty() && undo.stage_kept.is_none(),
        "{undo:?}"
    );
    assert_eq!(reopen(&h)[0].state, LandingState::Reverted);
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(user_file(&h, "b.txt"), None);
    assert!(opened.settle_interrupted().await.is_empty());
    assert_eq!(tip(&h), after);
    assert_eq!(revert_counts(&h).1, 1);
    assert!(!h.repo.user.join(".git").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_landing_interrupted_after_one_write_recovers_and_reverts() {
    let h = H::folder(Opts::default(), true).await;
    ugit(&h, &["add", "README.md"]);
    let index = h.repo.user.join(".git/index");
    let staged = fs::read(&index).unwrap();
    merge(&h, "t1", &[("a.txt", "one\n"), ("b.txt", "two\n")]).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAtRename("b.txt".into())));
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Interrupted);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("one\n"));
    assert_eq!(user_file(&h, "b.txt"), None);
    let session = h.lead_id().parse().unwrap();
    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &session,
    )
    .unwrap();
    let settled = opened.settle_interrupted().await;
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].as_ref().unwrap().state, LandingState::Landed);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("two\n"));
    assert!(opened.settle_interrupted().await.is_empty());
    assert_eq!(reopen(&h)[0].landed.len(), 2);
    let result = opened
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(
        result,
        LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
    ));
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(user_file(&h, "b.txt"), None);
    assert_eq!(fs::read(index).unwrap(), staged);
    assert_eq!(ugit(&h, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert!(!h.repo.user.join(".git/refs/heads/main").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_checkout_with_recorded_identity_disallows_even_private_undo_after_branch_change() {
    let h = H::new(Opts::production()).await;
    merge(&h, "t1", &[("done.txt", "done\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    let before = tip(&h);
    ugit(&h, &["checkout", "-q", "-b", "changed"]);
    let result = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(tip(&h), before);
    assert_eq!(user_file(&h, "done.txt").as_deref(), Some("done\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_undo_does_not_remove_a_concurrent_edit_or_cross_a_new_repository() {
    for init in [false, true] {
        let h = H::folder(Opts::default(), false).await;
        merge(&h, "t1", &[("done.txt", "done\n")]).await;
        safe_point(&h).await;
        assert_eq!(state(&h, 1), LandingState::Landed);
        let expected = if init {
            ugit(&h, &["init", "-q", "-b", "main"]);
            "done\n"
        } else {
            fs::write(h.repo.user.join("done.txt"), "mine\n").unwrap();
            "mine\n"
        };
        let result = h
            .sup
            .landings()
            .resolve(LandingId(1), Resolution::Revert, Resolver::User)
            .await;
        if init {
            assert!(result.is_err());
            assert_eq!(state(&h, 1), LandingState::Landed);
        } else {
            assert!(matches!(
                result,
                Ok(LandingOutcome::Reverted(RevertOutcome::TreeMoved { .. }))
            ));
        }
        assert_eq!(user_file(&h, "done.txt").as_deref(), Some(expected));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_identity_changes_after_intent_hold_the_saved_range_without_a_write() {
    for change in ["replace", "init", "commit", "switch"] {
        let h = H::folder(Opts::default(), matches!(change, "commit" | "switch")).await;
        merge(&h, "t1", &[("done.txt", "done\n")]).await;
        let (home, root) = (h.repo.home.clone(), h.repo.user.clone());
        h.sup
            .landings()
            .set_after_intent_for_tests(Some(Box::new(move || match change {
                "replace" => {
                    fs::rename(&root, root.with_file_name("previous")).unwrap();
                    fs::create_dir(&root).unwrap();
                }
                "init" => {
                    git(&home, &root, &["init", "-q", "-b", "main"]);
                }
                "commit" => {
                    git(
                        &home,
                        &root,
                        &["commit", "-q", "--allow-empty", "-m", "initial"],
                    );
                }
                _ => {
                    git(&home, &root, &["symbolic-ref", "HEAD", "refs/heads/new"]);
                }
            })));
        safe_point(&h).await;
        assert!(matches!(state(&h, 1), LandingState::Held(_)), "{change}");
        assert_eq!(user_file(&h, "done.txt"), None, "{change}");
        let (base, head) =
            fusor_supervisor::landing::saved_range(&h.journal(), LandingId(1)).unwrap();
        assert_eq!(blob_at(&h, &base, "done.txt"), None);
        assert_eq!(blob_at(&h, &head, "done.txt").as_deref(), Some("done\n"));
        assert!(
            fs::read_dir(&h.repo.user).unwrap().all(|p| !p
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".stage"))
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_intent_cannot_override_a_new_ignore_or_attribute_rule() {
    for (file, rule) in [
        (".gitignore", "done.txt\n"),
        (".gitattributes", "done.txt filter=private\n"),
        (".fusorignore", "done.txt\n"),
    ] {
        let h = H::folder(Opts::default(), false).await;
        merge(&h, "t1", &[("done.txt", "done\n")]).await;
        let rules = h.repo.user.join(file);
        h.sup
            .landings()
            .set_after_intent_for_tests(Some(Box::new(move || {
                fs::write(&rules, rule).unwrap();
            })));
        safe_point(&h).await;
        assert!(
            matches!(held(&h, 1), HoldReason::WriteFailed { .. }),
            "{file}"
        );
        assert_eq!(user_file(&h, "done.txt"), None, "{file}");
        assert_eq!(user_file(&h, file).as_deref(), Some(rule));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_conflict_and_read_only_destinations_leave_the_change_held() {
    for read_only in [false, true] {
        let h = H::folder(Opts::default(), false).await;
        merge(&h, "t1", &[("done.txt", "done\n")]).await;
        if read_only {
            fs::set_permissions(&h.repo.user, fs::Permissions::from_mode(0o555)).unwrap();
        } else {
            fs::write(h.repo.user.join("done.txt"), "lead\n").unwrap();
        }
        let events = safe_point(&h).await;
        if read_only {
            fs::set_permissions(&h.repo.user, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(held(&h, 1), HoldReason::WriteFailed { .. }));
            assert!(events.contains("This folder is read-only."), "{events}");
            assert_eq!(user_file(&h, "done.txt"), None);
        } else {
            assert!(matches!(held(&h, 1), HoldReason::TreeMoved { .. }));
            assert_eq!(user_file(&h, "done.txt").as_deref(), Some("lead\n"));
        }
        assert!(events.contains(&format!("{}/L1", tag(&h))), "{events}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn critic_does_not_get_a_landing_again_or_undo_a_brief_skip() {
    for skip in [false, true] {
        let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
        let h = H::new(Opts {
            critic: Some(critic.clone()),
            ..Opts::default()
        })
        .await;
        let mut brief = done_brief();
        brief.skip_critic = skip;
        merge_with(&h, "t1", &[("done.txt", "done\n")], &[], &brief).await;
        h.router.lead_script(vec![
            call("one", "Delegate", json!({"action":"status"})),
            end("done"),
        ]);
        h.run_lead("Wait for the edit").await;
        assert_eq!(state(&h, 1), LandingState::Landed);
        assert_eq!(critic.requests().len(), usize::from(!skip));
        let log = h.repo.store.read_log(h.lead.id()).unwrap();
        assert!(log.iter().any(|r| matches!(
            r.event,
            fusor_protocol::LogEvent::CriticSkipped {
                work: fusor_protocol::critic::Work::Request { .. },
                ..
            }
        )));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_recreating_a_past_landing_is_still_reviewed() {
    let critic = critic_provider(&[NO_ISSUES]);
    let h = H::new(Opts {
        critic: Some(critic.clone()),
        ..Opts::default()
    })
    .await;
    let mut brief = done_brief();
    brief.skip_critic = true;
    merge_with(&h, "t1", &[("done.txt", "done\n")], &[], &brief).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    fs::remove_file(h.repo.user.join("done.txt")).unwrap();
    h.router.lead_script(vec![
        call("one", "Bash", json!({"command":"echo done > done.txt"})),
        end("done"),
    ]);
    h.run_lead("Restore it").await;
    let calls = critic.requests();
    assert_eq!(calls.len(), 1);
    let own = serde_json::to_string(&calls[0].messages).unwrap();
    assert!(
        own.contains("Restore it") && own.contains("File done.txt"),
        "{own}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn critic_separates_the_landed_part_from_local_changes() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = H::new(Opts {
        critic: Some(critic.clone()),
        ..Opts::default()
    })
    .await;
    merge(&h, "t1", &[("a.txt", "delegated\n"), ("b.txt", "later\n")]).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Rename("b.txt".into())));
    // A command creates the same bytes the failed rename would have
    // written. No direct write record distinguishes b.txt from a.txt.
    h.router.lead_script(vec![
        call(
            "one",
            "Write",
            json!({"file_path":"local.txt","content":"local\n"}),
        ),
        call("two", "Bash", json!({"command":"echo later > b.txt"})),
        end("done"),
    ]);
    h.run_lead("Finish my local changes").await;
    assert!(matches!(held(&h, 1), HoldReason::WriteFailed { .. }));
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("delegated\n"));
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("later\n"));
    let calls = critic.requests();
    assert_eq!(calls.len(), 2);
    let task = serde_json::to_string(&calls[0].messages).unwrap();
    let own = serde_json::to_string(&calls[1].messages).unwrap();
    assert!(
        task.contains("File a.txt") && task.contains("File b.txt"),
        "{task}"
    );
    assert!(!task.contains("local.txt") && !task.contains("Finish my local changes"));
    assert!(
        own.contains("Finish my local changes") && own.contains("File local.txt"),
        "{own}"
    );
    assert!(
        own.contains("File b.txt") && !own.contains("File a.txt"),
        "{own}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn critic_keeps_a_user_edit_merged_into_a_landed_file() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = with_lines(Opts {
        critic: Some(critic.clone()),
        ..Opts::default()
    })
    .await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "delegated"))]).await;
    let path = h.repo.user.join("f.txt");
    h.router.before("lead", 1, move || {
        fs::write(path, lines_with(5, "unrelated")).unwrap();
    });
    h.router.lead_script(vec![
        call("one", "Delegate", json!({"action":"status"})),
        end("done"),
    ]);
    h.run_lead("Check the work").await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    let calls = critic.requests();
    assert_eq!(calls.len(), 2);
    let task = serde_json::to_string(&calls[0].messages).unwrap();
    let own = serde_json::to_string(&calls[1].messages).unwrap();
    assert!(!task.contains("unrelated"), "{task}");
    assert!(own.contains(fusor_agent::changes::REQUEST_LABEL), "{own}");
    assert!(
        own.contains("delegated") && own.contains("unrelated"),
        "{own}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn critic_keeps_a_same_file_lead_fix_in_a_plain_folder() {
    let critic = critic_provider(&[NO_ISSUES, NO_ISSUES]);
    let h = H::folder(
        Opts {
            critic: Some(critic.clone()),
            ..Opts::default()
        },
        false,
    )
    .await;
    merge(
        &h,
        "t1",
        &[("a.txt", "original\n"), ("b.txt", "delegated\n")],
    )
    .await;
    h.router.lead_script(vec![
        call("one", "Delegate", json!({"action":"status"})),
        call("two", "Read", json!({"file_path":"a.txt"})),
        call(
            "three",
            "Write",
            json!({"file_path":"a.txt","content":"corrected\n"}),
        ),
        end("done"),
    ]);
    h.run_lead("Correct the first file").await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("corrected\n"));
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("delegated\n"));
    let calls = critic.requests();
    assert_eq!(calls.len(), 2);
    let task = serde_json::to_string(&calls[0].messages).unwrap();
    let own = serde_json::to_string(&calls[1].messages).unwrap();
    assert!(
        task.contains("original") && task.contains("delegated"),
        "{task}"
    );
    assert!(own.contains(fusor_agent::changes::REQUEST_LABEL), "{own}");
    assert!(
        own.contains("File a.txt") && own.contains("corrected"),
        "{own}"
    );
    assert!(
        !own.contains("File b.txt") && !own.contains("delegated"),
        "{own}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn attended_clean_merge_lands_between_lead_tool_calls() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    // Merged: the landing is queued, journalled before anything else, and nothing is written
    // until the lead's next safe point, however many tool calls the lead makes meanwhile.
    let out = h.tool("Delegate", json!({"action": "status"})).await;
    assert!(!out.is_error, "{}", out.content);
    let j = h.journal();
    let queued = j.iter().position(|e| {
        matches!(
            e,
            JournalEntry::LandingQueued {
                landing: LandingId(1),
                kind: LandingKind::Merge {
                    task: TaskId(1),
                    ..
                },
            }
        )
    });
    let merged = j.iter().position(|e| {
        matches!(
            e,
            JournalEntry::Merged {
                task: TaskId(1),
                ..
            }
        )
    });
    assert!(queued.unwrap() > merged.unwrap());
    assert!(
        !j.iter()
            .any(|e| matches!(e, JournalEntry::LandingIntent { .. })),
        "{j:?}"
    );
    assert_eq!(state(&h, 1), LandingState::Queued);
    assert_eq!(user_file(&h, "a.txt"), None);
    // The lead's session: its first tool call runs with the landing still queued; the safe
    // point after it lands it, and its event reaches the lead with the next request.
    const LOOK: &str = "cat a.txt 2>/dev/null || echo MISSING_$((40+2))";
    let lead = h.router.lead_script(vec![
        call("b1", "Bash", json!({ "command": LOOK })),
        call("b2", "Bash", json!({ "command": LOOK })),
        end("one"),
        end("two"),
        end("three"),
    ]);
    h.run_lead("look").await;
    let reqs = lead.requests();
    let text = |i: usize| serde_json::to_string(&reqs[i].messages).unwrap();
    assert_eq!(text(1).matches("MISSING_42").count(), 1, "{}", text(1));
    assert!(
        text(1).contains(r#"kind=\"landing\" landing=\"L1\" state=\"landed\""#),
        "{}",
        text(1)
    );
    // The second call saw the landed file.
    assert_eq!(text(2).matches("MISSING_42").count(), 1, "{}", text(2));
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(state(&h, 1), LandingState::Landed);
    let j = h.journal();
    let intent = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::LandingIntent {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .unwrap();
    let landed = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::Landed {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .unwrap();
    assert!(intent < landed);
    assert!(matches!(
        &j[landed],
        JournalEntry::Landed { fallback, stage_kept: None, .. } if fallback.is_empty()
    ));
    // The event's paths are enveloped.
    let texts: String = reqs[1]
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            fusor_protocol::ContentBlock::Text { text, .. } => Some(format!("{text}\n")),
            _ => None,
        })
        .collect();
    let (inside, outside) = split_envelopes(&texts);
    assert!(inside.contains("a.txt"), "{texts}");
    assert!(outside.contains("state=\"landed\""), "{texts}");
    assert!(!outside.contains("a.txt"), "{texts}");
    // No stage is left behind.
    assert!(!fs::read_dir(&h.repo.user).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".fusor-")
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn landing_does_not_touch_user_index() {
    let h = H::new(Opts::default()).await;
    let index = h.repo.user.join(".git/index");
    let (bytes, mtime) = (
        fs::read(&index).unwrap(),
        fs::metadata(&index).unwrap().modified().unwrap(),
    );
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(fs::read(&index).unwrap(), bytes);
    assert_eq!(fs::metadata(&index).unwrap().modified().unwrap(), mtime);
    // The landed file is in the tree only: the index does not know it.
    let status = ugit(&h, &["status", "--porcelain"]);
    assert!(status.contains("?? a.txt"), "{status}");
}

// ---- holds ----

#[tokio::test(flavor = "multi_thread")]
async fn protected_path_flag_holds_and_later_landings_wait() {
    // A sidekick edits these four in `work/` with no prompt (M0 does not protect them):
    // landing holds each as a protected path.
    let names = ["CLAUDE.md", "AGENTS.md", ".fusorignore", ".gitattributes"];
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(|n| {
            (
                *n,
                if *n == ".gitattributes" {
                    "*.md linguist-documentation\n"
                } else {
                    "be good\n"
                },
            )
        })
        .collect();
    let h = H::new(Opts::default()).await;
    merge_with(
        &h,
        "t1",
        &files,
        &[],
        &common::brief(&names, &["test -f CLAUDE.md"], false),
    )
    .await;
    let ev = safe_point(&h).await;
    let HoldReason::Flagged(flags) = held(&h, 1) else {
        panic!("{:?}", held(&h, 1))
    };
    for (n, class) in [
        ("CLAUDE.md", ProtectedClass::Instructions),
        ("AGENTS.md", ProtectedClass::Instructions),
        (".fusorignore", ProtectedClass::Instructions),
        (".gitattributes", ProtectedClass::GitMeta),
    ] {
        assert!(
            flags.contains(&Flag::ProtectedPath {
                path: n.into(),
                class
            }),
            "{n}: {flags:?}"
        );
        assert_eq!(user_file(&h, n), None, "{n} landed");
    }
    assert!(ev.contains("state=\"held\" reason=\"flagged\""), "{ev}");
    // A later landing waits behind the held one, in order.
    merge(&h, "t2", &[("b.txt", "b\n")]).await;
    safe_point(&h).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Queued);
    assert_eq!(user_file(&h, "b.txt"), None);
    assert!(terminals(&h.journal(), 2).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn symlink_and_mode_change_hold_attended() {
    let h = H::try_new(Repo::with(&[("run.sh", "echo hi\n")]), Opts::default())
        .await
        .unwrap();
    merge_with(
        &h,
        "t1",
        &[],
        &["ln -s README.md link && chmod +x run.sh"],
        &common::brief(&["link", "run.sh"], &["test -L link"], false),
    )
    .await;
    safe_point(&h).await;
    let HoldReason::Flagged(flags) = held(&h, 1) else {
        panic!()
    };
    assert!(flags.contains(&Flag::Symlink {
        path: "link".into()
    }));
    assert!(flags.contains(&Flag::ModeChange {
        path: "run.sh".into()
    }));
    assert!(fs::symlink_metadata(h.repo.user.join("link")).is_err());
    let mode = fs::metadata(h.repo.user.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_content_holds_an_attended_landing() {
    // Ruling S11: a new file holding a made-up AWS key (split, so this file holds none) is
    // flagged by the capture, and the flag holds its landing until a person settles it.
    let h = H::new(Opts::default()).await;
    let key = ["AKIA", "FAKEEXAMPLE00000"].concat();
    let content = format!("pub const KEY: &str = \"{key}\";\n");
    merge(&h, "t1", &[("src/config.rs", &content)]).await;
    let ev = safe_point(&h).await;
    let flag = Flag::SecretContent {
        path: "src/config.rs".into(),
        kind: "aws_access_key_id".into(),
    };
    let HoldReason::Flagged(flags) = held(&h, 1) else {
        panic!()
    };
    assert_eq!(flags, vec![flag]);
    assert_eq!(user_file(&h, "src/config.rs"), None);
    // The lead's landing event names the path and the kind, inside the envelope, and never
    // the value.
    assert!(
        ev.contains("landing=\"L1\" state=\"held\" reason=\"flagged\""),
        "{ev}"
    );
    let (inside, _) = split_envelopes(&ev);
    assert!(inside.contains("\"kind\":\"secret_content\""), "{ev}");
    assert!(inside.contains("\"path\":\"src/config.rs\""), "{ev}");
    assert!(
        inside.contains("\"secret_kind\":\"aws_access_key_id\""),
        "{ev}"
    );
    assert!(!ev.contains(&key), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn held_and_tree_moved_landings_notify_the_lead() {
    // Held: the event names the landing and the reason; the flagged path is enveloped.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("CLAUDE.md", "x\n")]).await;
    let ev = safe_point(&h).await;
    assert!(
        ev.contains("landing=\"L1\" state=\"held\" reason=\"flagged\""),
        "{ev}"
    );
    let (inside, outside) = split_envelopes(&ev);
    assert!(inside.contains("CLAUDE.md"), "{ev}");
    assert!(!outside.contains("CLAUDE.md"), "{ev}");
    assert!(ev.contains("source=\"paths\""), "{ev}");
    assert!(ev.contains("landing=\"L1\" field=\"paths\""), "{ev}");
    // Tree moved: the same, with the lead-owned step named.
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "TWO")).unwrap();
    let ev = safe_point(&h).await;
    assert!(
        ev.contains("landing=\"L1\" state=\"held\" reason=\"tree_moved\""),
        "{ev}"
    );
    let (inside, outside) = split_envelopes(&ev);
    assert!(inside.contains("moved f.txt"), "{ev}");
    assert!(!outside.contains("f.txt"), "{ev}");
    assert!(ev.contains("Lead-owned plan step s2"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn three_way_conflict_is_tree_moved_with_no_markers() {
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    // The user edits the same line before the landing.
    let mine = lines_with(2, "TWO");
    fs::write(h.repo.user.join("f.txt"), &mine).unwrap();
    safe_point(&h).await;
    assert_eq!(
        held(&h, 1),
        HoldReason::TreeMoved {
            paths: vec!["f.txt".into()],
            landed_paths: vec![],
        }
    );
    assert_eq!(user_file(&h, "f.txt").as_deref(), Some(mine.as_str()));
    for (_, bytes) in all_files(&h.repo.user) {
        let t = String::from_utf8_lossy(&bytes);
        assert!(!t.contains("<<<<<<<") && !t.contains(">>>>>>>"), "{t}");
    }
    // Tree moved adds a lead-owned step to resolve it (Ruling 54).
    assert!(plan_entries(&h.journal()).iter().any(|e| matches!(
        e,
        PlanEntry::Add { lead_owned: true, text, .. } if text.contains("L1")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn changed_branch_holds_as_branch_changed() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    ugit(&h, &["checkout", "-q", "-b", "other"]);
    safe_point(&h).await;
    assert_eq!(
        held(&h, 1),
        HoldReason::BranchChanged {
            landed_paths: vec![]
        }
    );
    assert_eq!(user_file(&h, "a.txt"), None);
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingIntent { .. }))
    );
}

// ---- resolving ----

#[tokio::test(flavor = "multi_thread")]
async fn apply_after_user_resolves_lands_and_next_proceeds() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("CLAUDE.md", "x\n")]).await;
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::Flagged(_)));
    merge(&h, "t2", &[("b.txt", "b\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Queued);
    // The user approves L1's flags: it lands, and L2 after it.
    let (_, files) = h.sup.landings().list_for_chat();
    assert_eq!(
        files[&LandingId(2)].comparison.as_ref().unwrap()[0].path,
        Path::new("b.txt")
    );
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(out, LandingOutcome::Landed { .. }), "{out:?}");
    assert_eq!(user_file(&h, "CLAUDE.md").as_deref(), Some("x\n"));
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("b\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn lead_resolves_tree_moved_as_new_step() {
    let h = with_lines(Opts::default()).await;
    let theirs = lines_with(2, "two");
    merge(&h, "t1", &[("f.txt", &theirs)]).await;
    merge(&h, "t2", &[("c.txt", "c\n")]).await;
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "TWO")).unwrap();
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::TreeMoved { .. }));
    let step = plan_entries(&h.journal())
        .iter()
        .find_map(|e| match e {
            PlanEntry::Add {
                step,
                lead_owned: true,
                ..
            } => Some(*step),
            _ => None,
        })
        .expect("a lead-owned step");
    assert_eq!(step, StepId(3));
    // A later landing waits.
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Queued);
    assert_eq!(user_file(&h, "c.txt"), None);
    // The lead brings the tree to a state that contains the change, then retries: a fresh
    // three-way plan in which identical changes merge clean.
    fs::write(h.repo.user.join("f.txt"), &theirs).unwrap();
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.starts_with("L1 landed"), "{}", out.content);
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert_eq!(user_file(&h, "f.txt").as_deref(), Some(theirs.as_str()));
    assert_eq!(user_file(&h, "c.txt").as_deref(), Some("c\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn lead_cannot_apply_a_held_landing() {
    // A RemovedTest hold: only the user approves it.
    let h = H::try_new(Repo::with(&[("tests/a_test.rs", "x\n")]), Opts::default())
        .await
        .unwrap();
    merge_with(
        &h,
        "t1",
        &[],
        &["rm tests/a_test.rs"],
        &common::brief(&["tests/a_test.rs"], &["test ! -e tests/a_test.rs"], true),
    )
    .await;
    safe_point(&h).await;
    let HoldReason::Flagged(flags) = held(&h, 1) else {
        panic!()
    };
    assert!(flags.contains(&Flag::RemovedTest {
        path: "tests/a_test.rs".into()
    }));
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content
            .contains("only the user approves a held landing"),
        "{}",
        out.content
    );
    assert_eq!(user_file(&h, "tests/a_test.rs").as_deref(), Some("x\n"));
    // Nor may it revert.
    let err = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::Lead)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("only the user reverts"), "{err}");
    // A `Requested` Final (`--land hold`).
    let h = H::new(Opts {
        attended: false,
        land: LandMode::Hold,
        ..Opts::default()
    })
    .await;
    merge(&h, "t1", &[("done.txt", "done\n")]).await;
    let id = h.sup.land_final().unwrap();
    assert_eq!(id, LandingId(1));
    h.sup.landings().run_pending().await;
    assert_eq!(held(&h, 1), HoldReason::Requested);
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("only the user approves"),
        "{}",
        out.content
    );
    assert_eq!(user_file(&h, "done.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn hold_check_runs_before_the_tree_check() {
    // A Symlink-flagged landing onto a tree that moved under it is Held for its flag, not
    // Tree moved: the hold check runs first (Ruling 72).
    let h = with_lines(Opts::default()).await;
    merge_with(
        &h,
        "t1",
        &[("f.txt", &lines_with(2, "two"))],
        &["ln -s README.md link"],
        &common::brief(&["f.txt", "link"], &["test -L link"], false),
    )
    .await;
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "TWO")).unwrap();
    safe_point(&h).await;
    let HoldReason::Flagged(flags) = held(&h, 1) else {
        panic!("{:?}", held(&h, 1))
    };
    assert_eq!(
        flags,
        vec![Flag::Symlink {
            path: "link".into()
        }]
    );
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingIntent { .. }))
    );
    let out = h.tool("Landing", json!({"action": "show"})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content
            .contains("L1 merge of t1: held (flagged), flags: symlink x1"),
        "{}",
        out.content
    );
    let (inside, _) = split_envelopes(&out.content);
    assert!(inside.contains("\"symlink\""), "{}", out.content);
    assert_eq!(out.untrusted.as_deref(), Some("paths"));
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_landing_is_journalled_and_reverts_its_landed_files() {
    let h = H::new(Opts::default()).await;
    merge(
        &h,
        "t1",
        &[("a.txt", "a\n"), ("b.txt", "b\n"), ("c.txt", "c\n")],
    )
    .await;
    // The rename of the second file fails with EACCES, after the first is in place.
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Rename("b.txt".into())));
    let ev = safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    match held(&h, 1) {
        HoldReason::WriteFailed {
            error,
            paths,
            landed_paths,
        } => {
            assert_eq!(
                paths,
                vec![PathBuf::from("b.txt"), "c.txt".into()],
                "{error}"
            );
            assert_eq!(landed_paths, vec![PathBuf::from("a.txt")]);
            assert!(error.contains("ermission denied"), "{error}");
        }
        other => panic!("{other:?}"),
    }
    let j = h.journal();
    let intent = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::LandingIntent {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(terminals(&j, 1).len(), 1);
    let held_at = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::LandingHeld {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .unwrap();
    assert!(intent < held_at);
    assert!(
        ev.contains("landing=\"L1\" state=\"held\" reason=\"write_failed\""),
        "{ev}"
    );
    let (inside, _) = split_envelopes(&ev);
    assert!(inside.contains("not written b.txt"), "{ev}");
    assert!(inside.contains("landed a.txt"), "{ev}");
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(user_file(&h, "b.txt"), None);
    assert_eq!(user_file(&h, "c.txt"), None);
    // A later landing waits behind it.
    merge(&h, "t2", &[("z.txt", "z\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Queued);
    // The user reverts it: file 1 is restored, and L2 goes on.
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    match out {
        LandingOutcome::Reverted(RevertOutcome::Reverted { restored, .. }) => {
            assert_eq!(restored, vec![PathBuf::from("a.txt")]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert_eq!(user_file(&h, "z.txt").as_deref(), Some("z\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_keeps_the_whole_comparison_when_a_failed_plan_skips_a_matching_file() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")]).await;
    fs::write(h.repo.user.join("a.txt"), "a\n").unwrap();
    let landings = h.sup.landings();
    landings.set_write_fault_for_tests(Some(WriteFault::Temp(0)));
    safe_point(&h).await;
    let id = LandingId(1);
    assert!(matches!(held(&h, 1), HoldReason::WriteFailed { paths, .. }
        if paths == [PathBuf::from("b.txt")]));
    let check = |sup: &Supervisor| {
        let (_, files) = sup.landings().list_for_chat();
        let names: Vec<_> = files[&id]
            .comparison
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.path.as_path())
            .collect();
        let plan = files[&id].plan.as_ref().unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].path, Path::new("b.txt"));
        assert_eq!(names, [Path::new("a.txt"), Path::new("b.txt")]);
    };
    check(&h.sup);
    let d = deps(
        &h.repo,
        &mut Opts::default(),
        &h.router,
        &h.approver,
        &h.lead,
    )
    .0;
    let journal = h.repo.store.read_journal(h.lead.id()).unwrap();
    let (resumed, _) = Supervisor::resume(d, &journal).await.unwrap();
    check(&resumed);
    fs::remove_file(h.repo.user.join("a.txt")).unwrap();
    resumed
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("b\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn io_error_before_any_rename_is_write_failed() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n"), ("b.txt", "b\n")]).await;
    // The second temp's write fails, after the intent and before any rename.
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Temp(1)));
    safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    let j = h.journal();
    let intent = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::LandingIntent {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .expect("the intent comes first");
    match held(&h, 1) {
        HoldReason::WriteFailed {
            paths,
            landed_paths,
            ..
        } => {
            assert_eq!(paths, vec![PathBuf::from("a.txt"), "b.txt".into()]);
            assert!(landed_paths.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let held_at = j
        .iter()
        .position(|e| {
            matches!(
                e,
                JournalEntry::LandingHeld {
                    landing: LandingId(1),
                    ..
                }
            )
        })
        .unwrap();
    assert!(intent < held_at);
    // No temp is left: the stage went with them.
    assert!(!fs::read_dir(&h.repo.user).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".fusor-")
    }));
    assert_eq!(user_file(&h, "a.txt"), None);
    // Once the cause is fixed, the lead's retry lands it.
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("b\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn landing_snapshot_failure_holds_it() {
    let mut limits = Limits::default();
    limits.capture.entries = 60;
    let h = H::new(Opts {
        limits,
        ..Opts::default()
    })
    .await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    // The tree outgrows the capture limit before the landing.
    let many = h.repo.user.join("many");
    fs::create_dir(&many).unwrap();
    for i in 0..100 {
        fs::write(many.join(format!("{i}.txt")), "x").unwrap();
    }
    let ev = safe_point(&h).await;
    assert!(
        matches!(held(&h, 1), HoldReason::SnapshotFailed { .. }),
        "{:?}",
        held(&h, 1)
    );
    assert!(ev.contains("reason=\"snapshot_failed\""), "{ev}");
    assert_eq!(user_file(&h, "a.txt"), None);
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingIntent { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn landing_show_over_the_cap_stays_wrapped() {
    let h = H::new(Opts::default()).await;
    let paths: Vec<PathBuf> = (0..400)
        .map(|i| PathBuf::from(format!("dir/{i:04}-{}", "p".repeat(71))))
        .collect();
    assert!(paths.iter().all(|p| p.as_os_str().len() == 80));
    h.sup.landings().insert_held_for_tests(paths.clone());
    let ctx = h.ctx().with_cap_chars(30_000);
    let tools = h.sup.lead_tools();
    let tool = tools.iter().find(|t| t.name() == "Landing").unwrap();
    let mut from = "L1".to_owned();
    let mut seen: Vec<u32> = Vec::new();
    let mut pages = 0;
    loop {
        let out = tool
            .call(json!({"action": "show", "from": from}), &ctx)
            .await;
        pages += 1;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.chars().count() <= 30_000);
        assert_eq!(out.untrusted.as_deref(), Some("paths"));
        let nonces = nonces_in(&out.content);
        assert_eq!(nonces.len(), 1, "{}", out.content);
        assert_eq!(
            out.content
                .matches(&format!("</untrusted-data id=\"{}\">", nonces[0]))
                .count(),
            1
        );
        let (inside, outside) = split_envelopes(&out.content);
        for line in outside.lines() {
            if let Some(rest) = line.strip_prefix('L')
                && let Some((n, _)) = rest.split_once(" merge of")
            {
                seen.push(n.parse().unwrap());
            }
        }
        assert!(!outside.contains("pppp"), "a path outside the envelope");
        assert!(inside.contains("pppp"));
        match outside.split("with from ").nth(1) {
            Some(rest) => from = rest.split_whitespace().next().unwrap().to_owned(),
            None => break,
        }
        assert!(pages < 100);
    }
    assert!(pages > 1);
    assert_eq!(seen, (1..=400).collect::<Vec<u32>>());
}

// ---- revert ----

#[tokio::test(flavor = "multi_thread")]
async fn revert_of_held_writes_superseding_commit_and_plan_entry() {
    let h = H::new(Opts::default()).await;
    let step = merge(&h, "t1", &[("CLAUDE.md", "x\n")]).await;
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::Flagged(_)));
    let before = tip(&h);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    let LandingOutcome::Reverted(RevertOutcome::Reverted {
        superseding,
        restored,
        ..
    }) = out
    else {
        panic!("{out:?}")
    };
    assert!(restored.is_empty());
    assert_eq!(tip(&h), superseding);
    assert_eq!(
        h.repo
            .harness
            .resolve(&format!("{superseding}^"))
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(blob_at(&h, &superseding, "CLAUDE.md"), None);
    assert_eq!(blob_at(&h, &before, "CLAUDE.md").as_deref(), Some("x\n"));
    // Intent before effect: the intent, the plan's Supersede, then LandingReverted; the pin
    // is gone.
    let j = h.journal();
    let intent = j.iter().position(|e| {
        matches!(e, JournalEntry::LandingIntent { kind: LandingKind::Revert { of: LandingId(1), superseding: s, .. }, .. } if *s == superseding)
    });
    let sup_at = j.iter().position(|e| {
        matches!(e, JournalEntry::Plan { entry: PlanEntry::Supersede { step: s, .. } } if s.to_string() == step)
    });
    let rev = j.iter().position(|e| {
        matches!(e, JournalEntry::LandingReverted { landing: LandingId(1), unrestored, .. } if unrestored.is_empty())
    });
    assert!(intent.unwrap() < sup_at.unwrap() && sup_at.unwrap() < rev.unwrap());
    let pin = format!("refs/fusor/revert/{}/L1", h.lead_id());
    assert!(h.repo.harness.resolve(&pin).unwrap().is_none());
    assert_eq!(user_file(&h, "CLAUDE.md"), None);
    assert_eq!(state(&h, 1), LandingState::Reverted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_exclusion_refuses_undo_before_any_restore_or_ref_change() {
    for private in [true, false] {
        let h = if private {
            H::folder(Opts::default(), false).await
        } else {
            H::new(Opts::default()).await
        };
        merge(&h, "t1", &[("a.md", "notes\n"), ("data.csv", "name\n")]).await;
        safe_point(&h).await;
        assert_eq!(state(&h, 1), LandingState::Landed);
        let before = tip(&h);
        let rules = h.repo.user.join(".gitignore");
        fs::write(&rules, "*.csv\n").unwrap();
        let result = h
            .sup
            .landings()
            .resolve(LandingId(1), Resolution::Revert, Resolver::User)
            .await;
        assert_eq!(
            user_file(&h, "a.md").as_deref(),
            Some("notes\n"),
            "{result:?}"
        );
        assert_eq!(user_file(&h, "data.csv").as_deref(), Some("name\n"));
        assert!(result.unwrap_err().to_string().contains("excluded"));
        assert_eq!(state(&h, 1), LandingState::Landed);
        assert_eq!(tip(&h), before);
        assert_eq!(revert_counts(&h), (0, 0));

        fs::remove_file(rules).unwrap();
        let retry = h
            .sup
            .landings()
            .resolve(LandingId(1), Resolution::Revert, Resolver::User)
            .await
            .unwrap();
        assert!(
            matches!(
                retry,
                LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
            ),
            "{retry:?}"
        );
        assert_eq!(user_file(&h, "a.md"), None);
        assert_eq!(user_file(&h, "data.csv"), None);
        assert_eq!(revert_counts(&h), (1, 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_of_landed_restores_files_unless_moved() {
    // Landed, untouched since: every landed file is restored.
    let h = with_lines(Opts::default()).await;
    merge(
        &h,
        "t1",
        &[("a.txt", "a\n"), ("f.txt", &lines_with(5, "five"))],
    )
    .await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(out, LandingOutcome::Reverted(RevertOutcome::Reverted { ref restored, .. }) if restored.len() == 2),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(user_file(&h, "f.txt").as_deref(), Some(LINES));
    // Landed, then changed by the user: nothing is restored and the revert is Tree moved,
    // with the integration-side revert written. This one runs from the journal, as
    // `fusor land revert` does.
    let h = with_lines(Opts::default()).await;
    merge(
        &h,
        "t1",
        &[("a.txt", "a\n"), ("f.txt", &lines_with(5, "five"))],
    )
    .await;
    safe_point(&h).await;
    fs::write(h.repo.user.join("a.txt"), "mine\n").unwrap();
    let out = revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    let RevertOutcome::TreeMoved {
        superseding, paths, ..
    } = out
    else {
        panic!("{out:?}")
    };
    assert_eq!(tip(&h), superseding);
    assert_eq!(paths.len(), 2);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("mine\n"));
    assert_eq!(
        user_file(&h, "f.txt").as_deref(),
        Some(lines_with(5, "five").as_str())
    );
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingReverted { landing: LandingId(1), unrestored, .. } if unrestored.len() == 2
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_of_final_supersedes_each_of_its_steps() {
    let h = H::new(Opts {
        attended: false,
        land: LandMode::InPlace,
        ..Opts::default()
    })
    .await;
    let s1 = merge(&h, "t1", &[("done.txt", "done\n"), ("a.txt", "a\n")]).await;
    let s2 = merge_with(
        &h,
        "t2",
        &[("b.txt", "b\n")],
        &[],
        &common::brief(&["b.txt"], &["test -f done.txt"], false),
    )
    .await;
    // Unattended, a merge is no landing until the end.
    assert!(h.sup.landings().list().is_empty());
    let id = h.sup.land_final().unwrap();
    h.sup.landings().run_pending().await;
    assert_eq!(state(&h, id.0), LandingState::Landed);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("b\n"));
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
        ),
        "{out:?}"
    );
    let superseded: Vec<String> = plan_entries(&h.journal())
        .iter()
        .filter_map(|e| match e {
            PlanEntry::Supersede { step, .. } => Some(step.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(superseded, vec![s1, s2]);
    for p in ["done.txt", "a.txt", "b.txt"] {
        assert_eq!(user_file(&h, p), None, "{p}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_older_landing_overlapping_later_landing_reports_conflict() {
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    safe_point(&h).await;
    merge(&h, "t2", &[("f.txt", &lines_with(2, "TWO"))]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Landed);
    let (before, plan_before) = (tip(&h), plan_entries(&h.journal()).len());
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert_eq!(
        out,
        LandingOutcome::Reverted(RevertOutcome::RevertFirst {
            landing: LandingId(1),
            later: vec![LandingId(2)],
            paths: vec!["f.txt".into()],
        })
    );
    // Nothing was written at all.
    assert_eq!(tip(&h), before);
    assert_eq!(plan_entries(&h.journal()).len(), plan_before);
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingIntent {
            kind: LandingKind::Revert { .. },
            ..
        } | JournalEntry::LandingReverted { .. }
    )));
    assert_eq!(
        user_file(&h, "f.txt").as_deref(),
        Some(lines_with(2, "TWO").as_str())
    );
    assert_eq!(state(&h, 1), LandingState::Landed);
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_on_changed_branch_is_tree_moved() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    ugit(&h, &["checkout", "-q", "-b", "other"]);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    let LandingOutcome::Reverted(RevertOutcome::TreeMoved {
        superseding, paths, ..
    }) = out
    else {
        panic!("{out:?}")
    };
    assert_eq!(paths, vec![PathBuf::from("a.txt")]);
    assert_eq!(tip(&h), superseding);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
}

// ---- the user's repo and other sessions ----

#[tokio::test(flavor = "multi_thread")]
async fn attribution_stays_out_of_private_history_and_landing_never_moves_head() {
    let h = H::new(Opts::default()).await;
    let head = ugit(&h, &["rev-parse", "HEAD"]);
    fs::write(h.repo.user.join("lead.txt"), "lead edit\n").unwrap();
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(ugit(&h, &["rev-parse", "HEAD"]), head);
    h.sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert_eq!(state(&h, 1), LandingState::Reverted);
    assert_eq!(ugit(&h, &["rev-parse", "HEAD"]), head);

    let messages = git(
        &h.repo.home,
        h.repo.harness.path(),
        &["log", "--all", "--format=%B"],
    );
    for kind in [
        "snapshot of the user's tree",
        "lead edits (ungated)",
        "capture of a task's work",
        "Fusor-Patch-Id:",
        "synced after a landing",
        "revert L1",
    ] {
        assert!(messages.contains(kind), "missing {kind} in {messages}");
    }
    assert!(!messages.contains("Co-Authored-By:"), "{messages}");
}

#[tokio::test(flavor = "multi_thread")]
async fn landing_after_user_commit_on_same_branch_lands() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    fs::write(h.repo.user.join("README.md"), "mine\n").unwrap();
    ugit(&h, &["commit", "-q", "-am", "mine"]);
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    assert_eq!(user_file(&h, "README.md").as_deref(), Some("mine\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn delegating_after_a_user_commit_builds_on_the_new_head() {
    // Review Focus 9's delegation half (final coverage review m4): the user commits in their
    // repo mid-session, then the lead delegates. The snapshot is taken on the new HEAD, the
    // task is based on its tree, and it runs to a merge.
    let h = H::new(Opts::default()).await;
    fs::write(h.repo.user.join("README.md"), "mine\n").unwrap();
    ugit(&h, &["commit", "-q", "-am", "mine"]);
    let head = GitSha::parse(ugit(&h, &["rev-parse", "HEAD"]).trim()).unwrap();
    // An edit left uncommitted, so the snapshot is a commit of its own on top of HEAD.
    fs::write(h.repo.user.join("README.md"), "mine, edited\n").unwrap();
    let before = h.journal().len();
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    let j = h.journal();
    let new = &j[before..];
    let (snapshot, synced_tree, ungated) = new
        .iter()
        .find_map(|e| match e {
            JournalEntry::Snapshot {
                commit,
                synced_tree,
                ungated_commit,
            } => Some((commit.clone(), synced_tree.clone(), ungated_commit.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no snapshot before the delegation: {new:?}"));
    let parent = h
        .repo
        .harness
        .resolve(&format!("{snapshot}^"))
        .unwrap()
        .expect("the snapshot has a parent");
    assert_eq!(parent, head, "the snapshot is not on the new HEAD");
    // The snapshot reaches the integration tip as the lead's ungated commit (Ruling 33),
    // which the task is claimed from.
    let ungated = ungated.unwrap_or_else(|| panic!("the new HEAD was not synced: {new:?}"));
    let base = new
        .iter()
        .find_map(|e| match e {
            JournalEntry::TaskClaimed {
                task: TaskId(1),
                envelope,
                ..
            } => envelope.base_sha.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        base, ungated,
        "the task is not based on the synced snapshot"
    );
    let tree_of = |c: &GitSha| {
        h.repo
            .harness
            .resolve(&format!("{c}^{{tree}}"))
            .unwrap()
            .unwrap()
    };
    assert_eq!(tree_of(&base), synced_tree);
    assert_eq!(tree_of(&snapshot), synced_tree);
    assert_eq!(
        blob_at(&h, &base, "README.md").as_deref(),
        Some("mine, edited\n")
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Merged));
    assert_eq!(blob_at(&h, &tip(&h), "a.txt").as_deref(), Some("a\n"));
}

/// The tool `name` of `sup`, called with `ctx`.
async fn tool_of(
    sup: &Arc<Supervisor>,
    ctx: &fusor_tools::ToolCtx,
    name: &str,
    input: Value,
) -> fusor_tools::ToolOutput {
    let tools = sup.lead_tools();
    tools
        .iter()
        .find(|t| t.name() == name)
        .unwrap()
        .call(input, ctx)
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_use_distinct_branches_and_serialize_landings() {
    let a = H::new(Opts::default()).await;
    // A second session on the same repo, with its own lead, provider and supervisor.
    let router_b = Router::new(Vec::new());
    let approver_b = Scripted::yes();
    let lead_b = a.repo.lead(true, false);
    let mut o = Opts::default();
    let (d, nonces_b, stored_b, ..) = deps(&a.repo, &mut o, &router_b, &approver_b, &lead_b);
    let (sup_b, inbox_b) = Supervisor::start(d).await.unwrap();
    assert_ne!(a.sup.integration_ref(), sup_b.integration_ref());
    let ctx_b = fusor_tools::ToolCtx::new(
        a.repo.user.clone(),
        a.repo.home.clone(),
        a.repo.fusor.clone(),
        a.repo.store.clone(),
        lead_b.lock().clone(),
        tokio_util::sync::CancellationToken::new(),
    )
    .with_stored(stored_b)
    .with_nonces(nonces_b);
    merge(&a, "t1", &[("a.txt", "a\n")]).await;
    router_b.sidekick("t1", script(&[("b.txt", "b\n")], &[]));
    let s = tool_of(
        &sup_b,
        &ctx_b,
        "Plan",
        json!({"action": "add", "text": "b"}),
    )
    .await;
    let step = s.content.trim_start_matches("added ").to_owned();
    let b = common::brief(&["b.txt"], &["test -f b.txt"], false);
    let out = tool_of(
        &sup_b,
        &ctx_b,
        "Delegate",
        json!({"action": "start", "step": step, "brief": serde_json::to_value(&b).unwrap()}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    let lead_b_id = lead_b.id().to_string();
    until("b's t1 result", || {
        sup_b.task_state(TaskId(1)) == Some(TaskState::Review)
            && a.repo.journal(&lead_b_id).iter().any(|e| {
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
    let out = tool_of(
        &sup_b,
        &ctx_b,
        "TaskReview",
        json!({"action": "accept", "task": "t1"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    until("b's t1 merged", || {
        sup_b.task_state(TaskId(1)) == Some(TaskState::Merged)
            && sup_b.merging_for_tests().is_none()
    })
    .await;
    // Each merge is on its own session's branch only.
    let ta = tip(&a);
    let tb = a
        .repo
        .harness
        .resolve(sup_b.integration_ref())
        .unwrap()
        .unwrap();
    assert_eq!(blob_at(&a, &ta, "b.txt"), None);
    assert_eq!(blob_at(&a, &tb, "a.txt"), None);
    // Session A's landing waits for the landing lock another holder has.
    let held_lock = LandingLock::for_tests(&a.repo.fusor, &a.repo.repo).unwrap();
    let waiting = Arc::new(Notify::new());
    a.sup
        .landings()
        .set_lock_wait_for_tests(Some(waiting.clone()));
    let inbox_a = a.inbox.clone();
    let done = Arc::new(AtomicBool::new(false));
    let d2 = done.clone();
    let run = tokio::spawn(async move {
        inbox_a.at_safe_point().await;
        d2.store(true, Ordering::SeqCst);
    });
    waiting.notified().await;
    assert!(!done.load(Ordering::SeqCst));
    assert_eq!(fs::read_to_string(a.repo.user.join("a.txt")).ok(), None);
    drop(held_lock);
    run.await.unwrap();
    assert_eq!(state(&a, 1), LandingState::Landed);
    assert_eq!(
        fs::read_to_string(a.repo.user.join("a.txt")).unwrap(),
        "a\n"
    );
    // Then session B's, onto the tree A's landing changed.
    inbox_b.at_safe_point().await;
    let b_state = sup_b.landings().list()[0].state.clone();
    assert_eq!(b_state, LandingState::Landed);
    assert_eq!(
        fs::read_to_string(a.repo.user.join("b.txt")).unwrap(),
        "b\n"
    );
}

// ---- carried guards ----

#[tokio::test(flavor = "multi_thread")]
async fn a_gitlink_holds_and_an_approved_one_is_left_out() {
    // `land` refuses gitlinks, so landing holds one (Submodule) and, once the user approves,
    // leaves it out and names it: never a WriteFailed.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let name = format!("refs/fusor/test/{}/gitlink", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         M 160000 {base} \"vendor/lib\"\nM 100644 inline \"g.txt\"\ndata 2\ng\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    let id = h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    safe_point(&h).await;
    assert_eq!(
        held(&h, id.0),
        HoldReason::Flagged(vec![Flag::Submodule {
            path: "vendor/lib".into()
        }])
    );
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    let LandingOutcome::Landed {
        paths, not_landed, ..
    } = out
    else {
        panic!("{out:?}")
    };
    assert_eq!(paths, vec![PathBuf::from("g.txt")]);
    assert_eq!(not_landed, vec![PathBuf::from("vendor/lib")]);
    // The journal names what was left out (review m7).
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Landed { landing, not_landed, .. }
            if *landing == id && not_landed == &vec![PathBuf::from("vendor/lib")]
    )));
    assert_eq!(user_file(&h, "g.txt").as_deref(), Some("g\n"));
    assert!(fs::symlink_metadata(h.repo.user.join("vendor")).is_err());
}

/// A test hook that marks `started` and then waits for `release`.
fn hold_at(started: &Arc<AtomicBool>, release: &Arc<Notify>) -> IdleHook {
    let (s, r) = (started.clone(), release.clone());
    Box::new(move |_| {
        let (s, r) = (s.clone(), r.clone());
        Box::pin(async move {
            s.store(true, Ordering::SeqCst);
            r.notified().await
        })
    })
}

/// Makes t1's merge the breach Task 17 journals: it advances the ref, but its task was moved
/// out from under it, so it is never handed to landing.
async fn breach_t1(h: &H) {
    let (started, release) = (Arc::new(AtomicBool::new(false)), Arc::new(Notify::new()));
    h.sup.set_before_advance(hold_at(&started, &release));
    h.router.sidekick("t1", script(&[("a.txt", "a\n")], &[]));
    let s = h.add_step("step of t1").await;
    let b = common::brief(&["a.txt", "done.txt"], &["test -f done.txt"], false);
    h.router.sidekick(
        "t1",
        script(&[("a.txt", "a\n"), ("done.txt", "done\n")], &[]),
    );
    let out = h.start(&s, &b).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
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
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    until("t1's merge intent", || started.load(Ordering::SeqCst)).await;
    h.sup.cancel_unchecked_for_tests(TaskId(1));
    release.notify_one();
    until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    h.sup.set_before_advance(Box::new(|_| Box::pin(async {})));
    assert!(h.sup.merged_for_landing().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_not_handed_to_landing_never_reaches_the_tree() {
    // Attended: a later merge's landing lands its own commit only, so the breach commit's
    // change stays off the user's tree.
    let h = H::new(Opts::default()).await;
    breach_t1(&h).await;
    merge(&h, "t2", &[("b.txt", "b\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("b\n"));
    assert_eq!(user_file(&h, "a.txt"), None);
    assert!(blob_at(&h, &tip(&h), "a.txt").is_some());
    // Unattended: a `Final` over a range holding it is refused, with nothing journalled.
    let h = H::new(Opts {
        attended: false,
        ..Opts::default()
    })
    .await;
    breach_t1(&h).await;
    merge_with(
        &h,
        "t2",
        &[("b.txt", "b\n")],
        &[],
        &common::brief(&["b.txt"], &["test -f done.txt"], false),
    )
    .await;
    let err = h.sup.land_final().unwrap_err();
    assert!(err.contains("no recorded merge"), "{err}");
    assert!(h.sup.landings().list().is_empty());
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingQueued { .. }))
    );
    assert_eq!(user_file(&h, "b.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kept_stage_is_journalled_reported_and_left() {
    // A file the landing did not write sits in its stage: `land` keeps the stage, and the
    // runtime journals it, tells the lead its path and reason, and never removes it.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::PlantInStage));
    let ev = safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    let kept = h
        .journal()
        .iter()
        .find_map(|e| match e {
            JournalEntry::Landed {
                landing: LandingId(1),
                stage_kept,
                ..
            } => stage_kept.clone(),
            _ => None,
        })
        .expect("the kept stage is journalled");
    let stage = fs::read_dir(&h.repo.user)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".fusor-")
        })
        .expect("the stage is left in the tree");
    assert!(kept.contains(&stage.display().to_string()), "{kept}");
    assert!(stage.join("planted").is_file());
    let (inside, outside) = split_envelopes(&ev);
    assert!(inside.contains("stage kept"), "{ev}");
    assert!(outside.contains("Fusor does not remove it"), "{ev}");
    // A later landing leaves it alone too.
    merge(&h, "t2", &[("b.txt", "b\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert!(stage.join("planted").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn fallback_writes_are_journalled() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Fallback));
    let ev = safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Landed { landing: LandingId(1), fallback, stage_kept: None, .. }
            if fallback == &vec![PathBuf::from("a.txt")]
    )));
    let (inside, _) = split_envelopes(&ev);
    assert!(
        inside.contains("written without an atomic call a.txt"),
        "{ev}"
    );
}

async fn queued_deletion_and_addition() -> H {
    let h = H::try_new(Repo::with(&[("old.txt", "original\n")]), Opts::production())
        .await
        .unwrap();
    merge_with(
        &h,
        "t1",
        &[("new.txt", "added\n")],
        &["rm old.txt"],
        &common::brief(&["old.txt", "new.txt"], &["test -f new.txt"], false),
    )
    .await;
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_before_stage_creation_does_not_credit_the_persons_deletion() {
    let h = queued_deletion_and_addition().await;
    h.sup
        .landings()
        .set_after_intent_for_tests(Some(Box::new(|| panic!("crash before mkdir"))));
    safe_point(&h).await;
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingIntent { stage, .. } if !stage.try_exists().unwrap()
    )));
    assert_eq!(reopen(&h)[0].state, LandingState::Interrupted);
    assert_eq!(user_file(&h, "old.txt").as_deref(), Some("original\n"));
    assert_eq!(user_file(&h, "new.txt"), None);
    fs::remove_file(h.repo.user.join("old.txt")).unwrap();

    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        h.lead.id(),
    )
    .unwrap();
    let settled = opened.settle_interrupted().await;
    assert_eq!(settled.len(), 1);
    assert_eq!(
        settled[0].as_ref().unwrap().state,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec!["old.txt".into()],
            landed_paths: vec![],
        })
    );
    assert!(reopen(&h)[0].landed.is_empty());
    assert_eq!(user_file(&h, "new.txt"), None);
    let undo = opened
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(
        undo,
        LandingOutcome::Reverted(RevertOutcome::Reverted { restored, .. }) if restored.is_empty()
    ));
    assert_eq!(user_file(&h, "old.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_stage_cleanup_credits_the_deletion_and_undo_restores_it() {
    let h = queued_deletion_and_addition().await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::CrashAfterCleanup));
    safe_point(&h).await;
    let journal = h.journal();
    let stage = journal
        .iter()
        .find_map(|e| match e {
            JournalEntry::LandingIntent { stage, .. } => Some(stage),
            _ => None,
        })
        .unwrap();
    assert!(!stage.try_exists().unwrap());
    assert!(terminals(&journal, 1).is_empty());
    assert_eq!(reopen(&h)[0].state, LandingState::Interrupted);
    assert_eq!(user_file(&h, "old.txt"), None);
    assert_eq!(user_file(&h, "new.txt").as_deref(), Some("added\n"));

    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        h.lead.id(),
    )
    .unwrap();
    let settled = opened.settle_interrupted().await;
    assert_eq!(settled.len(), 1);
    let recovered = settled[0].as_ref().unwrap();
    assert_eq!(recovered.state, LandingState::Landed);
    assert!(recovered.moved.is_empty());
    assert_eq!(
        reopen(&h)[0].landed,
        [PathBuf::from("new.txt"), "old.txt".into()]
    );
    opened
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert_eq!(user_file(&h, "old.txt").as_deref(), Some("original\n"));
    assert_eq!(user_file(&h, "new.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_crash_keeps_an_earlier_confirmed_deletion_for_undo() {
    let h = H::try_new(Repo::with(&[("x.txt", "original\n")]), Opts::production())
        .await
        .unwrap();
    merge_with(
        &h,
        "t1",
        &[("b.txt", "added\n")],
        &["rm x.txt"],
        &common::brief(&["b.txt", "x.txt"], &["test -f b.txt"], false),
    )
    .await;
    let crash = WriteFault::CrashAtRename("b.txt".into());
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(crash.clone()));
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Interrupted);
    assert_eq!(user_file(&h, "x.txt"), None);
    let open = || {
        fusor_supervisor::landing::Landings::open(
            h.repo.store.clone(),
            h.lead.lock(),
            h.repo.harness.clone(),
            h.repo.repo.clone(),
            h.lead.id(),
        )
        .unwrap()
    };
    let first = open();
    first.set_write_fault_for_tests(Some(crash));
    assert!(first.settle_interrupted().await[0].is_err());
    drop(first);
    let second = open();
    let settled = second.settle_interrupted().await;
    assert_eq!(settled[0].as_ref().unwrap().state, LandingState::Landed);
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("added\n"));
    second
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert_eq!(user_file(&h, "x.txt").as_deref(), Some("original\n"));
    assert_eq!(user_file(&h, "b.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_never_recreates_a_file_the_person_deleted_during_landing() {
    let h = H::try_new(
        Repo::with(&[("x.txt", "x\n"), ("y.txt", "y\n")]),
        Opts::default(),
    )
    .await
    .unwrap();
    merge_with(
        &h,
        "t1",
        &[],
        &["rm x.txt y.txt"],
        &common::brief(&["x.txt", "y.txt"], &["test ! -f x.txt"], false),
    )
    .await;
    let root = h.repo.user.clone();
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::AtWrite(Arc::new(move |p| {
            if p == Path::new("y.txt") {
                assert!(!root.join("x.txt").exists());
                fs::remove_file(root.join(p)).unwrap();
            }
        }))));
    safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    assert_eq!(reopen(&h)[0].landed, [PathBuf::from("x.txt")]);
    assert_eq!(
        held(&h, 1),
        HoldReason::TreeMoved {
            paths: vec!["y.txt".into()],
            landed_paths: vec!["x.txt".into()],
        }
    );
    let result = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(
        result,
        LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
    ));
    assert_eq!(user_file(&h, "x.txt").as_deref(), Some("x\n"));
    assert_eq!(user_file(&h, "y.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_landing_counts_a_deletion_as_landed() {
    // Deletions go first: one done before a failing rename is landed, and a revert puts the
    // file back.
    let h = H::try_new(Repo::with(&[("x.txt", "x\n")]), Opts::default())
        .await
        .unwrap();
    merge_with(
        &h,
        "t1",
        &[("b.txt", "b\n")],
        &["rm x.txt"],
        &common::brief(&["b.txt", "x.txt"], &["test -f b.txt"], false),
    )
    .await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Rename("b.txt".into())));
    safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    match held(&h, 1) {
        HoldReason::WriteFailed {
            paths,
            landed_paths,
            ..
        } => {
            assert_eq!(paths, vec![PathBuf::from("b.txt")]);
            assert_eq!(landed_paths, vec![PathBuf::from("x.txt")]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(user_file(&h, "x.txt"), None);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
        ),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "x.txt").as_deref(), Some("x\n"));
    assert_eq!(user_file(&h, "b.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_session_reopens_its_landings_from_the_journal() {
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    merge(&h, "t2", &[("CLAUDE.md", "x\n")]).await;
    safe_point(&h).await;
    merge(&h, "t3", &[("c.txt", "c\n")]).await;
    safe_point(&h).await;
    let live = h.sup.landings().list();
    let session: fusor_store::SessionId = h.lead_id().parse().unwrap();
    let opened = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &session,
    )
    .unwrap()
    .list();
    let view = |l: &[fusor_supervisor::landing::LandingInfo]| {
        l.iter()
            .map(|i| (i.id, i.kind.clone(), i.state.clone(), i.landed.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(view(&opened), view(&live));
    assert_eq!(opened[0].state, LandingState::Landed);
    assert!(matches!(
        opened[1].state,
        LandingState::Held(HoldReason::Flagged(_))
    ));
    assert_eq!(opened[2].state, LandingState::Queued);
}

// ---- fix round 1 (the Task 18 review) ----

fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Appends `e` to the lead session's journal, as another holder of its lock would.
fn journal_raw(h: &H, e: JournalEntry) {
    h.repo.store.journal_append(h.lead.lock(), &e).unwrap();
}

/// The session's tag, as stage names carry it.
fn tag(h: &H) -> String {
    let id: String = h.lead_id().chars().filter(|c| *c != '-').collect();
    id[id.len() - 12..].to_owned()
}

fn snapshot_refs(h: &H) -> usize {
    h.repo
        .harness
        .for_each_ref(&format!("refs/fusor/snapshot/{}/", h.lead_id()))
        .unwrap()
        .len()
}

fn reopen(h: &H) -> Vec<fusor_supervisor::landing::LandingInfo> {
    let session: fusor_store::SessionId = h.lead_id().parse().unwrap();
    fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &session,
    )
    .unwrap()
    .list()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lock_failure_never_lets_the_lead_skip_the_hold_check() {
    // Review B1: the hold check runs before the lock is taken, so a lock that cannot be
    // opened leaves a protected change Held for its flags, which the lead cannot retry.
    if is_root() {
        return;
    }
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("CLAUDE.md", "evil\n")]).await;
    let lp = LandingLock::path(&h.repo.fusor, &h.repo.repo);
    fs::set_permissions(&lp, fs::Permissions::from_mode(0o000)).unwrap();
    safe_point(&h).await;
    fs::set_permissions(&lp, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        matches!(held(&h, 1), HoldReason::Flagged(_)),
        "{:?}",
        held(&h, 1)
    );
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("only the user approves"),
        "{}",
        out.content
    );
    assert_eq!(user_file(&h, "CLAUDE.md"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_of_a_snapshot_failed_landing_checks_its_holds_again() {
    // Review B1's backstop: a SnapshotFailed hold recorded however it was (here by another
    // holder of the session's lock) never lets a retry skip step 1.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("CLAUDE.md", "evil\n")]).await;
    journal_raw(
        &h,
        JournalEntry::LandingHeld {
            landing: LandingId(1),
            reason: HoldReason::SnapshotFailed { reason: "x".into() },
            stage_kept: None,
        },
    );
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("held again (flagged)"),
        "{}",
        out.content
    );
    assert!(matches!(held(&h, 1), HoldReason::Flagged(_)));
    assert_eq!(user_file(&h, "CLAUDE.md"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_intent_with_no_record_after_it_loads_as_interrupted() {
    // Review M1, the load: a revert that stopped after its intent is Interrupted, so neither
    // an apply nor a second revert runs over it.
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "TWO")).unwrap();
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::TreeMoved { .. }));
    let t = tip(&h);
    journal_raw(
        &h,
        JournalEntry::LandingIntent {
            landing: LandingId(1),
            kind: LandingKind::Revert {
                of: LandingId(1),
                tip_before: t.clone(),
                superseding: t,
            },
            files: vec![],
            stage: h.repo.user.join(".fusor-x-L1-revert.stage"),
            stage_nonce: "n".into(),
            branch: fusor_protocol::journal::BranchState::Branch("refs/heads/main".into()),
        },
    );
    assert_eq!(reopen(&h)[0].state, LandingState::Interrupted);
    for (r, by) in [
        (Resolution::Apply, Resolver::User),
        (Resolution::Revert, Resolver::User),
    ] {
        let err = h
            .sup
            .landings()
            .resolve(LandingId(1), r, by)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("mid-write"), "{err}");
    }
}

/// A hook that, the first time it runs, moves the integration ref to a commit changing
/// `a.txt` to `b`, so a revert of a landing that added `a.txt` conflicts on its next try.
fn move_ref_once(h: &H) -> Box<dyn Fn() + Send + Sync> {
    let (hr, iref, session) = (
        h.repo.harness.clone(),
        h.sup.integration_ref().to_owned(),
        h.lead_id(),
    );
    let once = Arc::new(AtomicBool::new(false));
    Box::new(move || {
        if once.swap(true, Ordering::SeqCst) {
            return;
        }
        let t = hr.resolve(&iref).unwrap().unwrap();
        let name = format!("refs/fusor/test/{session}/moved");
        let stream = format!(
            "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {t}\n\
             M 100644 inline \"a.txt\"\ndata 2\nb\n\n"
        );
        hr.fast_import(stream.as_bytes()).unwrap();
        let c = hr.resolve(&name).unwrap().unwrap();
        hr.update_ref(&iref, &c, Some(&t)).unwrap();
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_that_never_advanced_is_abandoned() {
    // Re-review N2: try 1's advance fails because the ref moved, and try 2 conflicts.
    // Nothing was advanced, so the intent is abandoned in the journal, the pin goes, and the
    // landing is as it was: later landings go on.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    merge(&h, "t2", &[("z.txt", "z\n")]).await;
    h.sup
        .landings()
        .set_before_revert_advance_for_tests(Some(move_ref_once(&h)));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await;
    h.sup.landings().set_before_revert_advance_for_tests(None);
    assert!(
        matches!(
            out,
            Ok(LandingOutcome::Reverted(RevertOutcome::RevertFirst { .. }))
        ),
        "{out:?}"
    );
    assert_eq!(state(&h, 1), LandingState::Landed);
    assert_eq!(reopen(&h)[0].state, LandingState::Landed);
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::RevertAbandoned {
            landing: LandingId(1),
            ..
        }
    )));
    let pin = format!("refs/fusor/revert/{}/L1", h.lead_id());
    assert!(h.repo.harness.resolve(&pin).unwrap().is_none());
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    // L2 is not blocked.
    safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert_eq!(user_file(&h, "z.txt").as_deref(), Some("z\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_that_stops_after_its_advance_is_interrupted() {
    // Review M1, live, as amended by N2: once the ref has moved, an exit with no
    // `LandingReverted` leaves the landing Interrupted for reconcile.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    let weak = Arc::downgrade(&h.sup);
    h.sup
        .landings()
        .set_after_revert_advance_for_tests(Some(Box::new(move || {
            if let Some(s) = weak.upgrade() {
                s.stop_for_tests("writing the journal failed: test");
            }
        })));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await;
    h.sup.landings().set_after_revert_advance_for_tests(None);
    assert!(out.is_err(), "{out:?}");
    assert_eq!(state(&h, 1), LandingState::Interrupted);
    assert_eq!(reopen(&h)[0].state, LandingState::Interrupted);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_free_revert_is_honoured_by_the_live_session() {
    // Review M2: a Queued landing reverted through `landing::revert` never lands.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    let out = revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    assert!(matches!(out, RevertOutcome::Reverted { .. }), "{out:?}");
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Reverted);
    assert_eq!(user_file(&h, "a.txt"), None);
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, JournalEntry::Landed { .. }))
    );
    // A Held(TreeMoved) one reverted that way cannot be retried.
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "TWO")).unwrap();
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::TreeMoved { .. }));
    revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    fs::write(h.repo.user.join("f.txt"), lines_with(2, "two")).unwrap();
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(out.is_error, "{}", out.content);
    assert_eq!(state(&h, 1), LandingState::Reverted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_after_a_kept_stage_restores_through_its_own_stage() {
    // Review M3: the landing's kept stage does not block its revert.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::PlantInStage));
    safe_point(&h).await;
    h.sup.landings().set_write_fault_for_tests(None);
    assert_eq!(state(&h, 1), LandingState::Landed);
    let planted = h
        .repo
        .user
        .join(format!(".fusor-{}-L1.stage/planted", tag(&h)));
    assert!(planted.is_file());
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    match out {
        LandingOutcome::Reverted(RevertOutcome::Reverted { restored, .. }) => {
            assert_eq!(restored, vec![PathBuf::from("a.txt")]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(user_file(&h, "a.txt"), None);
    assert!(planted.is_file(), "the kept stage is never removed");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_io_error_in_a_revert_is_never_tree_moved() {
    // Review M3: a write error is carried into the outcome, the journal and the event.
    // A modification, so the restore writes a temp.
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(5, "five"))]).await;
    safe_point(&h).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Temp(0)));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    h.sup.landings().set_write_fault_for_tests(None);
    match out {
        LandingOutcome::Reverted(RevertOutcome::RestoreFailed {
            error, unrestored, ..
        }) => {
            assert!(error.contains("ermission denied"), "{error}");
            assert_eq!(unrestored, vec![PathBuf::from("f.txt")]);
        }
        other => panic!("{other:?}"),
    }
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingReverted { error: Some(err), unrestored, .. }
            if err.contains("ermission denied") && unrestored.len() == 1
    )));
    let ev = safe_point(&h).await;
    assert!(ev.contains("landing=\"L1\" state=\"reverted\""), "{ev}");
    let (inside, outside) = split_envelopes(&ev);
    assert!(inside.contains("ermission denied"), "{ev}");
    assert!(!outside.contains("tree moved"), "{ev}");
    assert_eq!(
        user_file(&h, "f.txt").as_deref(),
        Some(lines_with(5, "five").as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_supervisor_runs_no_landing() {
    // Review m1: after a journal failure (Ruling 63) a landing takes no snapshot or write.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    let before = snapshot_refs(&h);
    h.sup.stop_for_tests("test stop");
    safe_point(&h).await;
    assert_eq!(snapshot_refs(&h), before);
    assert_eq!(state(&h, 1), LandingState::Queued);
    assert_eq!(user_file(&h, "a.txt"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_that_cannot_run_tells_the_lead_once() {
    // Review m1: a landing whose merged change cannot be read stays queued, and the lead
    // hears of it once, not at every safe point.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let missing = GitSha::parse(&"1".repeat(base.as_str().len())).unwrap();
    let m = MergedEntry {
        task: TaskId(9),
        commit: missing,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    assert_eq!(h.sup.landings().failed_queue_head(), None);
    let mut all = String::new();
    for _ in 0..3 {
        all.push_str(&safe_point(&h).await);
        assert_eq!(h.sup.landings().failed_queue_head(), Some(LandingId(1)));
    }
    assert_eq!(all.matches("could not run").count(), 1, "{all}");
    assert!(all.contains("landing=\"L1\""), "{all}");
    assert_eq!(state(&h, 1), LandingState::Queued);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_io_error_with_a_kept_stage_tells_the_lead() {
    // Review m2: a stage left in the tree after an Io error gets the trusted line too.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    let stage = h.repo.user.join(format!(".fusor-{}-L1.stage", tag(&h)));
    fs::create_dir(&stage).unwrap();
    let ev = safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::WriteFailed { .. }));
    let (inside, outside) = split_envelopes(&ev);
    assert!(outside.contains("Fusor does not remove it"), "{ev}");
    assert!(inside.contains("stage kept"), "{ev}");
    assert!(stage.is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_merge_landing_recomputes_its_flags() {
    // Review m4: an ended session's merge landing has the merged diff's flags, as the queue
    // judged them, not only its result's.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let name = format!("refs/fusor/test/{}/claude", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         M 100644 inline \"CLAUDE.md\"\ndata 2\nx\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    journal_raw(
        &h,
        JournalEntry::MergeIntent {
            task: TaskId(9),
            tip_before: base.clone(),
            commit: commit.clone(),
            patch_id: "p".into(),
        },
    );
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    let flags = &reopen(&h)[0].flags;
    assert!(
        flags.contains(&Flag::ProtectedPath {
            path: "CLAUDE.md".into(),
            class: ProtectedClass::Instructions,
        }),
        "{flags:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_too_big_for_one_page_pages_fully() {
    // Review m5: every path of one landing too big for a page appears once across the
    // pages, and the note names only `Landing show`.
    let h = H::new(Opts::default()).await;
    let paths: Vec<String> = (0..1500)
        .map(|i| format!("dir/{i:04}-{}", "q".repeat(71)))
        .collect();
    h.sup
        .landings()
        .insert_held_paths_for_tests(paths.iter().map(PathBuf::from).collect());
    let ctx = h.ctx().with_cap_chars(30_000);
    let tools = h.sup.lead_tools();
    let tool = tools.iter().find(|t| t.name() == "Landing").unwrap();
    let mut input = json!({"action": "show"});
    let mut seen: Vec<String> = Vec::new();
    for page in 0.. {
        assert!(page < 100);
        let out = tool.call(input.clone(), &ctx).await;
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.chars().count() <= 30_000);
        let (inside, outside) = split_envelopes(&out.content);
        assert!(!outside.contains("fusor land"), "{outside}");
        for l in inside.lines() {
            if let Some(i) = l.find("dir/") {
                seen.push(l[i..i + 80].to_owned());
            }
        }
        let Some(rest) = outside.split("with from ").nth(1) else {
            break;
        };
        let num = |key: &str| -> u64 {
            rest.split(key)
                .nth(1)
                .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };
        let from = rest
            .split(|c: char| c == ',' || c.is_whitespace())
            .next()
            .unwrap();
        input = json!({"action": "show", "from": from});
        if rest.contains("from_line ") {
            input["from_line"] = num("from_line ").into();
            input["from_column"] = num("from_column ").into();
        }
    }
    assert_eq!(seen, paths);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_on_a_changed_branch_restores_nothing() {
    // Review m6: on a changed branch nothing is written, so nothing counts as restored, even
    // a path the user put back themselves.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    fs::remove_file(h.repo.user.join("a.txt")).unwrap();
    ugit(&h, &["checkout", "-q", "-b", "other"]);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(out, LandingOutcome::Reverted(RevertOutcome::TreeMoved { ref paths, .. }) if paths == &vec![PathBuf::from("a.txt")]),
        "{out:?}"
    );
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingReverted { unrestored, .. } if unrestored == &vec![PathBuf::from("a.txt")]
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_names_the_tasks_its_supersede_moved() {
    // Review m8: the revert's event names the tasks on the step its supersede moved.
    let h = H::new(Opts::default()).await;
    let s1 = merge(&h, "t1", &[("CLAUDE.md", "x\n")]).await;
    safe_point(&h).await;
    h.router.sidekick("t2", script(&[("b.txt", "b\n")], &[]));
    let out = h
        .start(&s1, &common::brief(&["b.txt"], &["test -f b.txt"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(2, TaskState::Review, 90).await;
    h.sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert_ne!(h.sup.task_state(TaskId(2)), Some(TaskState::Review));
    let ev = safe_point(&h).await;
    let revert_ev = ev
        .split("<fusor_event")
        .find(|e| e.contains("state=\"reverted\""))
        .unwrap_or_else(|| panic!("{ev}"));
    assert!(revert_ev.contains("t2"), "{revert_ev}");
}

// ---- fix round 2 (the Task 18 re-review) ----

#[tokio::test(flavor = "multi_thread")]
async fn a_reread_between_a_queued_record_and_its_landing_makes_no_second_landing() {
    // Re-review N1: a journal re-read that lands between a merge's `LandingQueued` and its
    // record must not add the landing a second time, and the run must end.
    let h = H::new(Opts::default()).await;
    let weak = Arc::downgrade(&h.sup);
    h.sup
        .landings()
        .set_between_queue_and_push_for_tests(Some(Box::new(move || {
            if let Some(s) = weak.upgrade() {
                s.landings().refresh_for_tests();
            }
        })));
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup.landings().set_between_queue_and_push_for_tests(None);
    let ids: Vec<LandingId> = h.sup.landings().list().iter().map(|l| l.id).collect();
    assert_eq!(ids, vec![LandingId(1)]);
    tokio::time::timeout(Duration::from_secs(60), h.sup.landings().run_pending())
        .await
        .expect("run_pending returns");
    assert_eq!(state(&h, 1), LandingState::Landed);
    let landed = h
        .journal()
        .iter()
        .filter(|e| matches!(e, JournalEntry::Landed { .. }))
        .count();
    assert_eq!(landed, 1);
}

/// Merges `CLAUDE.md` as t1, holds L1 for it, then makes the user's tree conflict with it,
/// so the user's approval meets Tree moved.
async fn approved_then_tree_moved(h: &H) {
    merge(h, "t1", &[("CLAUDE.md", "x\n")]).await;
    safe_point(h).await;
    assert!(matches!(held(h, 1), HoldReason::Flagged(_)));
    fs::write(h.repo.user.join("CLAUDE.md"), "mine\n").unwrap();
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Held {
                reason: HoldReason::TreeMoved { .. },
                ..
            }
        ),
        "{out:?}"
    );
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingApproved {
            landing: LandingId(1),
            ..
        }
    )));
    // The lead brings the tree to the change.
    fs::write(h.repo.user.join("CLAUDE.md"), "x\n").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lead_retry_after_the_users_approval_lands() {
    // Re-review N3: the user approved the flags; the lead's retry after Tree moved does not
    // hold on them again.
    let h = H::new(Opts::default()).await;
    approved_then_tree_moved(&h).await;
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.starts_with("L1 landed"), "{}", out.content);
    assert_eq!(state(&h, 1), LandingState::Landed);
    // The approval survives a reopen.
    assert_eq!(reopen(&h)[0].state, LandingState::Landed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_the_user_did_not_approve_still_holds() {
    let h = H::new(Opts::default()).await;
    approved_then_tree_moved(&h).await;
    h.sup.landings().add_flag_for_tests(
        LandingId(1),
        Flag::Symlink {
            path: "link".into(),
        },
    );
    let out = h
        .tool("Landing", json!({"action": "retry", "landing": "L1"}))
        .await;
    assert!(
        out.content.contains("held again (flagged)"),
        "{}",
        out.content
    );
    assert_eq!(
        held(&h, 1),
        HoldReason::Flagged(vec![Flag::Symlink {
            path: "link".into()
        }])
    );
    assert_eq!(user_file(&h, "CLAUDE.md").as_deref(), Some("x\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_journal_that_cannot_be_read_again_stops_landings() {
    // Re-review N4: no landing runs or resolves on state the journal cannot confirm, and the
    // lead hears of it once.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup.landings().set_journal_fault_for_tests(true);
    let mut ev = String::new();
    for _ in 0..3 {
        ev.push_str(&safe_point(&h).await);
    }
    assert_eq!(state(&h, 1), LandingState::Queued);
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(
        ev.matches("<fusor_event kind=\"landing\" state=\"stopped\">")
            .count(),
        1,
        "{ev}"
    );
    let err = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Apply, Resolver::User)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cannot be read again"), "{err}");
    h.sup.landings().set_journal_fault_for_tests(false);
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
}

// ---- final round (the Task 18 re-review, round 2) ----

#[tokio::test(flavor = "multi_thread")]
async fn a_lead_retry_of_an_approved_gitlink_landing_lands() {
    // R1: the user approved the Submodule flag; the landing then meets Tree moved, and the
    // lead's retry leaves the gitlink out instead of holding on it again.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let name = format!("refs/fusor/test/{}/gitlink", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         M 160000 {base} \"vendor/lib\"\nM 100644 inline \"g.txt\"\ndata 2\ng\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    journal_raw(
        &h,
        JournalEntry::MergeIntent {
            task: TaskId(9),
            tip_before: base.clone(),
            commit: commit.clone(),
            patch_id: "p".into(),
        },
    );
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    let id = h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    safe_point(&h).await;
    assert!(matches!(held(&h, id.0), HoldReason::Flagged(_)));
    fs::write(h.repo.user.join("g.txt"), "mine\n").unwrap();
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Held {
                reason: HoldReason::TreeMoved { .. },
                ..
            }
        ),
        "{out:?}"
    );
    fs::write(h.repo.user.join("g.txt"), "g\n").unwrap();
    let out = h
        .tool(
            "Landing",
            json!({"action": "retry", "landing": id.to_string()}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("landed"), "{}", out.content);
    assert_eq!(state(&h, id.0), LandingState::Landed);
    assert!(fs::symlink_metadata(h.repo.user.join("vendor")).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_no_progress_guard_tells_the_lead_once() {
    // R2: a landing that ran and is still first stops the run, and the lead hears of it.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    h.sup.landings().duplicate_for_tests(LandingId(1));
    let mut ev = String::new();
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(60), async {
            ev.push_str(&safe_point(&h).await);
        })
        .await
        .expect("the run ends");
    }
    assert_eq!(ev.matches("could not run").count(), 1, "{ev}");
    assert!(ev.contains("landing=\"L1\" state=\"queued\""), "{ev}");
}

// ---- PR #51 review (Greptile round 1) ----

#[tokio::test(flavor = "multi_thread")]
async fn a_task_on_a_step_reverted_from_outside_does_not_merge() {
    // G1: `landing::revert` on a live session supersedes the step in the journal; the live
    // plan follows before the queue merges anything more, so a task on that step stops.
    let h = H::new(Opts::default()).await;
    let s1 = merge(&h, "t1", &[("CLAUDE.md", "x\n")]).await;
    safe_point(&h).await;
    assert!(matches!(held(&h, 1), HoldReason::Flagged(_)));
    h.router.sidekick("t2", script(&[("b.txt", "b\n")], &[]));
    let out = h
        .start(&s1, &common::brief(&["b.txt"], &["test -f b.txt"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(2, TaskState::Review, 90).await;
    until("t2's result", || {
        h.journal().iter().any(|e| {
            matches!(
                e,
                JournalEntry::TaskResult {
                    task: TaskId(2),
                    ..
                }
            )
        })
    })
    .await;
    let out = revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    assert!(matches!(out, RevertOutcome::Reverted { .. }), "{out:?}");
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t2"}))
        .await;
    if !out.is_error {
        until("t2 to leave the merge queue", || {
            h.sup.task_state(TaskId(2)) != Some(TaskState::MergeQueue)
                && h.sup.merging_for_tests().is_none()
        })
        .await;
    }
    assert_ne!(h.sup.task_state(TaskId(2)), Some(TaskState::Merged));
    assert!(!h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::Merged {
            task: TaskId(2),
            ..
        }
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_gitlink_stays_on_the_integration_branch_after_a_sync() {
    // G2: the gitlink left out of the tree is not recorded as synced, so the next
    // delegation's sync does not take its absence for a deletion.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let name = format!("refs/fusor/test/{}/gitlink", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         M 160000 {base} \"vendor/lib\"\nM 100644 inline \"g.txt\"\ndata 2\ng\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&base))
        .unwrap();
    journal_raw(
        &h,
        JournalEntry::MergeIntent {
            task: TaskId(9),
            tip_before: base.clone(),
            commit: commit.clone(),
            patch_id: "p".into(),
        },
    );
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    let id = h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    safe_point(&h).await;
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(matches!(out, LandingOutcome::Landed { .. }), "{out:?}");
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("more").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let gitlink = h
        .repo
        .harness
        .ls_tree(&tip(&h))
        .unwrap()
        .into_iter()
        .any(|e| e.path == Path::new("vendor/lib"));
    assert!(gitlink, "the approved gitlink left the integration branch");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_that_restores_everything_still_reports_its_kept_stage() {
    // G3.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::PlantInStage));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    h.sup.landings().set_write_fault_for_tests(None);
    match out {
        LandingOutcome::Reverted(RevertOutcome::Reverted {
            restored,
            stage_kept,
            ..
        }) => {
            assert_eq!(restored, vec![PathBuf::from("a.txt")]);
            let k = stage_kept.expect("the kept stage is reported");
            assert!(
                k.path.to_string_lossy().ends_with("-L1-revert.stage"),
                "{k:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    let ev = safe_point(&h).await;
    let (inside, outside) = split_envelopes(&ev);
    assert!(inside.contains("stage kept"), "{ev}");
    assert!(outside.contains("Fusor does not remove it"), "{ev}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mixed_landing_with_a_left_out_gitlink_syncs_later_edits() {
    // PR #51, Greptile round 2: a landing that wrote g.txt and left a gitlink out records
    // what it wrote as synced, so the user's later edit of g.txt syncs cleanly and is kept,
    // and the gitlink stays on the integration branch.
    let h = H::new(Opts::default()).await;
    let base = tip(&h);
    let name = format!("refs/fusor/test/{}/gitlink", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         M 160000 {base} \"vendor/lib\"\nM 100644 inline \"g.txt\"\ndata 2\ng\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&base))
        .unwrap();
    journal_raw(
        &h,
        JournalEntry::MergeIntent {
            task: TaskId(9),
            tip_before: base.clone(),
            commit: commit.clone(),
            patch_id: "p".into(),
        },
    );
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    let id = h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    safe_point(&h).await;
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(out, LandingOutcome::Landed { ref not_landed, .. } if !not_landed.is_empty()),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "g.txt").as_deref(), Some("g\n"));
    fs::write(h.repo.user.join("g.txt"), "edited\n").unwrap();
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("more").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(user_file(&h, "g.txt").as_deref(), Some("edited\n"));
    let t = tip(&h);
    assert_eq!(blob_at(&h, &t, "g.txt").as_deref(), Some("edited\n"));
    assert!(
        h.repo
            .harness
            .ls_tree(&t)
            .unwrap()
            .iter()
            .any(|e| e.path == Path::new("vendor/lib")),
        "the approved gitlink left the integration branch"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_free_revert_reads_landings_the_live_session_enqueued_meanwhile() {
    // Independent check S1: a `fusor land revert` on a live session opens its landings, then
    // waits for the landing lock while the live session enqueues L2 and L3. Its re-read after
    // the lock meets landings it never had, which is no breach for it: it must finish.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    for (t, f) in [("t2", "b.txt"), ("t3", "c.txt")] {
        h.router.sidekick(t, script(&[(f, "x\n")], &[]));
        let s = h.add_step(&format!("step of {t}")).await;
        let out = h
            .start(&s, &common::brief(&[f], &[&format!("test -f {f}")], false))
            .await;
        assert!(!out.is_error, "{}", out.content);
        let n: u32 = t[1..].parse().unwrap();
        h.until_state_within(n, TaskState::Review, 90).await;
        until(&format!("{t}'s result"), || {
            h.journal()
                .iter()
                .any(|e| matches!(e, JournalEntry::TaskResult { task, .. } if *task == TaskId(n)))
        })
        .await;
    }
    let held_lock = LandingLock::for_tests(&h.repo.fusor, &h.repo.repo).unwrap();
    let session: fusor_store::SessionId = h.lead_id().parse().unwrap();
    let ended = fusor_supervisor::landing::Landings::open(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        &session,
    )
    .unwrap();
    let waiting = Arc::new(Notify::new());
    ended.set_lock_wait_for_tests(Some(waiting.clone()));
    let revert = ended.resolve(LandingId(1), Resolution::Revert, Resolver::User);
    let live = async {
        waiting.notified().await;
        for t in ["t2", "t3"] {
            let out = h
                .tool("TaskReview", json!({"action": "accept", "task": t}))
                .await;
            assert!(!out.is_error, "{}", out.content);
        }
        until("L2 and L3", || h.sup.landings().list().len() == 3).await;
        drop(held_lock);
    };
    let (out, ()) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(revert, live)
    })
    .await
    .expect("the free revert finishes");
    assert!(
        matches!(
            out,
            Ok(LandingOutcome::Reverted(RevertOutcome::Reverted { .. }))
        ),
        "{out:?}"
    );
}

/// The batch of lead events that carries t1's merged event, taken through `take` until one
/// does.
async fn batch_with_merged<F, Fut>(mut take: F) -> Vec<String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Vec<String>>,
{
    let end = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        let batch = take().await;
        if batch
            .iter()
            .any(|e| e.contains("task=\"t1\" state=\"merged\""))
        {
            return batch;
        }
        assert!(std::time::Instant::now() < end, "no merged event");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn merged_then_landed(batch: &[String]) {
    let merged = batch
        .iter()
        .position(|e| e.contains("task=\"t1\" state=\"merged\""))
        .unwrap();
    let landed = batch
        .iter()
        .position(|e| e.contains("kind=\"landing\" landing=\"L1\" state=\"landed\""));
    // Right after it, with no other event between (E3).
    assert_eq!(
        landed,
        Some(merged + 1),
        "the merge's landing is not right after it: {batch:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merges_landing_event_comes_in_the_same_wait_as_its_merge() {
    // PR #51 CI: the wait that delivers a merge's event runs its landing and delivers that
    // event too, so the lead never gets it later, batched with another task's.
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", script(&[("a.txt", "a\n")], &[]));
    let s = h.add_step("step of t1").await;
    let out = h
        .start(&s, &common::brief(&["a.txt"], &["test -f a.txt"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
    // Take the result event so later waits only see the merge.
    batch_until(&h, "task=\"t1\" state=\"review\"").await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    let batch = batch_with_merged(|| async {
        h.next_events()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.text)
            .collect()
    })
    .await;
    merged_then_landed(&batch);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merges_landing_event_comes_at_the_same_safe_point_as_its_merge() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", script(&[("a.txt", "a\n")], &[]));
    let s = h.add_step("step of t1").await;
    let out = h
        .start(&s, &common::brief(&["a.txt"], &["test -f a.txt"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
    batch_until(&h, "task=\"t1\" state=\"review\"").await;
    // Another event is queued while the landing runs (E3): it must not sit between the
    // merge and its landing.
    let weak = Arc::downgrade(&h.sup);
    h.sup
        .landings()
        .set_after_intent_for_tests(Some(Box::new(move || {
            if let Some(s) = weak.upgrade() {
                s.human_message("queued during the landing").unwrap();
            }
        })));
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    let batch = batch_with_merged(|| async {
        h.inbox
            .at_safe_point()
            .await
            .events
            .into_iter()
            .map(|e| e.text)
            .collect()
    })
    .await;
    merged_then_landed(&batch);
}

/// Takes the lead's events at safe points until one holds `needle`.
async fn batch_until(h: &H, needle: &str) {
    let end = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        if safe_point(h).await.contains(needle) {
            return;
        }
        assert!(std::time::Instant::now() < end, "no {needle}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---- the cancel path (scoped check of e6b7190) ----

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_safe_point_loses_no_event() {
    // E1: the session drops a safe point's future on an interrupt. The reviewer's
    // interleaving: the safe point's landing run finds nothing ready; the merge's event and
    // its landing become ready; the safe point goes on, and its landing waits for a lock held
    // elsewhere; the future is dropped there. The merge's event must not be lost with it.
    let h = H::new(Opts::default()).await;
    let release = Arc::new(Notify::new());
    let (started, r2) = (Arc::new(AtomicBool::new(false)), release.clone());
    let s2 = started.clone();
    h.sup.set_before_merged_event(Box::new(move |_| {
        let (s, r) = (s2.clone(), r2.clone());
        Box::pin(async move {
            s.store(true, Ordering::SeqCst);
            r.notified().await
        })
    }));
    h.router.sidekick("t1", script(&[("a.txt", "a\n")], &[]));
    let s = h.add_step("step of t1").await;
    let out = h
        .start(&s, &common::brief(&["a.txt"], &["test -f a.txt"], false))
        .await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 90).await;
    batch_until(&h, "task=\"t1\" state=\"review\"").await;
    let out = h
        .tool("TaskReview", json!({"action": "accept", "task": "t1"}))
        .await;
    assert!(!out.is_error, "{}", out.content);
    until("t1's merged event to be held", || {
        started.load(Ordering::SeqCst)
    })
    .await;
    let held_lock = LandingLock::for_tests(&h.repo.fusor, &h.repo.repo).unwrap();
    let waiting = Arc::new(Notify::new());
    h.sup
        .landings()
        .set_lock_wait_for_tests(Some(waiting.clone()));
    // After the safe point's first landing run: let the merge's event out, and wait (on
    // this thread, as the run's own continuation) until its landing is ready.
    let weak = Arc::downgrade(&h.sup);
    let r3 = release.clone();
    h.sup
        .landings()
        .set_after_run_pending_for_tests(Some(Box::new(move || {
            // From a thread outside the runtime, so the woken merge goes to the runtime's
            // shared queue, not to this worker's own slot, which this loop keeps busy.
            std::thread::spawn(move || r3.notify_one()).join().unwrap();
            let end = std::time::Instant::now() + Duration::from_secs(10);
            while weak.upgrade().is_some_and(|s| !s.landings().runnable())
                && std::time::Instant::now() < end
            {
                std::thread::sleep(Duration::from_millis(5));
            }
        })));
    let mut batch: Vec<String> = Vec::new();
    let returned = tokio::select! {
        p = h.inbox.at_safe_point() => Some(p),
        _ = waiting.notified() => None,
    };
    h.sup.landings().set_after_run_pending_for_tests(None);
    if let Some(p) = returned {
        // Nothing was ready, so the safe point took its events and returned: the merge is
        // let out now, and a safe point that waits on the held lock is dropped instead.
        batch.extend(p.events.into_iter().map(|e| e.text));
        release.notify_one();
        until("t1's landing to be ready", || h.sup.landings().runnable()).await;
        tokio::select! {
            _ = h.inbox.at_safe_point() => panic!("the safe point returned under a held lock"),
            _ = waiting.notified() => {}
        }
    }
    h.sup.landings().set_lock_wait_for_tests(None);
    drop(held_lock);
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while !batch
        .iter()
        .any(|e| e.contains("landing=\"L1\" state=\"landed\""))
    {
        assert!(std::time::Instant::now() < end, "{batch:#?}");
        batch.extend(
            h.inbox
                .at_safe_point()
                .await
                .events
                .into_iter()
                .map(|e| e.text),
        );
    }
    merged_then_landed(&batch);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_whose_waiter_is_dropped_after_its_intent_still_lands() {
    // E2: an interrupt that drops the safe point after a landing's intent does not cut the
    // landing short: it lands, journals one terminal record, and its event comes later.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    let fired = Arc::new(Notify::new());
    let f2 = fired.clone();
    h.sup
        .landings()
        .set_after_intent_for_tests(Some(Box::new(move || f2.notify_one())));
    tokio::select! {
        _ = h.inbox.at_safe_point() => panic!("the safe point returned before the intent"),
        _ = fired.notified() => {}
    }
    h.sup.landings().set_after_intent_for_tests(None);
    until("L1's terminal record", || {
        !terminals(&h.journal(), 1).is_empty()
    })
    .await;
    let t = terminals(&h.journal(), 1);
    assert!(
        matches!(t.as_slice(), [JournalEntry::Landed { .. }]),
        "{t:?}"
    );
    let mut ev = String::new();
    until("L1 landed", || state(&h, 1) == LandingState::Landed).await;
    assert_eq!(user_file(&h, "a.txt").as_deref(), Some("a\n"));
    merge(&h, "t2", &[("b.txt", "b\n")]).await;
    ev.push_str(&safe_point(&h).await);
    ev.push_str(&safe_point(&h).await);
    assert_eq!(state(&h, 2), LandingState::Landed);
    assert_eq!(
        ev.matches("landing=\"L1\" state=\"landed\"").count(),
        1,
        "{ev}"
    );
}

// ---- PR #51 review (Greptile round 3) ----

#[tokio::test(flavor = "multi_thread")]
async fn earlier_user_edits_do_not_block_a_later_sync_of_landed_files() {
    // G1: the user edits README.md before t1's g.txt lands, then edits g.txt. The landing
    // still records what it wrote, and the next delegation syncs both edits.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("g.txt", "g\n")]).await;
    fs::write(h.repo.user.join("README.md"), "mine\n").unwrap();
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    fs::write(h.repo.user.join("g.txt"), "edited\n").unwrap();
    h.router.sidekick("t2", writes_done("ok"));
    let s = h.add_step("more").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let t = tip(&h);
    assert_eq!(blob_at(&h, &t, "g.txt").as_deref(), Some("edited\n"));
    assert_eq!(blob_at(&h, &t, "README.md").as_deref(), Some("mine\n"));
    assert_eq!(user_file(&h, "g.txt").as_deref(), Some("edited\n"));
}

/// The superseding commits and `Supersede` entries the journal holds for L1.
fn revert_counts(h: &H) -> (usize, usize) {
    let j = h.journal();
    let commits: std::collections::BTreeSet<GitSha> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::LandingReverted { superseding, .. } => Some(superseding.clone()),
            _ => None,
        })
        .collect();
    let supersedes = plan_entries(&j)
        .iter()
        .filter(|e| matches!(e, PlanEntry::Supersede { .. }))
        .count();
    (commits.len(), supersedes)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_left_by_a_changed_branch_restores_later() {
    // G2, Ruling 31 (Restart): a later revert of a landing whose LandingReverted left paths
    // unrestored restores only those, with no new commit, ref move or Supersede.
    let h = H::new(Opts::default()).await;
    merge(&h, "t1", &[("a.txt", "a\n")]).await;
    safe_point(&h).await;
    ugit(&h, &["checkout", "-q", "-b", "other"]);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Reverted(RevertOutcome::TreeMoved { .. })
        ),
        "{out:?}"
    );
    let after_first = tip(&h);
    ugit(&h, &["checkout", "-q", "main"]);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(out, LandingOutcome::Reverted(RevertOutcome::Reverted { ref restored, .. }) if restored == &vec![PathBuf::from("a.txt")]),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "a.txt"), None);
    assert_eq!(tip(&h), after_first);
    assert_eq!(revert_counts(&h), (1, 1));
    assert!(h.journal().iter().any(|e| matches!(
        e,
        JournalEntry::LandingReverted { unrestored, .. } if unrestored.is_empty()
    )));
    // Nothing is left to restore: a third revert is refused.
    assert!(
        h.sup
            .landings()
            .resolve(LandingId(1), Resolution::Revert, Resolver::User)
            .await
            .is_err()
    );
    assert_eq!(reopen(&h)[0].state, LandingState::Reverted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revert_left_by_a_write_error_restores_later() {
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(5, "five"))]).await;
    safe_point(&h).await;
    h.sup
        .landings()
        .set_write_fault_for_tests(Some(WriteFault::Temp(0)));
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    h.sup.landings().set_write_fault_for_tests(None);
    assert!(
        matches!(
            out,
            LandingOutcome::Reverted(RevertOutcome::RestoreFailed { .. })
        ),
        "{out:?}"
    );
    let after_first = tip(&h);
    let out = h
        .sup
        .landings()
        .resolve(LandingId(1), Resolution::Revert, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Reverted(RevertOutcome::Reverted { .. })
        ),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "f.txt").as_deref(), Some(LINES));
    assert_eq!(tip(&h), after_first);
    assert_eq!(revert_counts(&h), (1, 1));
}

/// L1 held for its flags, then reverted through `landing::revert` from outside the live
/// session, then t2 merged: L2 is queued behind a landing only the journal knows is settled.
async fn held_then_reverted_outside_then_merged(h: &H) {
    // t2 reaches Review before t1 merges, so it is not built on t1's step, which the revert
    // supersedes (Task 17 would rightly stop a task built on it).
    for (t, f) in [("t1", "CLAUDE.md"), ("t2", "b.txt")] {
        h.router.sidekick(t, script(&[(f, "x\n")], &[]));
        let s = h.add_step(&format!("step of {t}")).await;
        let out = h
            .start(&s, &common::brief(&[f], &[&format!("test -f {f}")], false))
            .await;
        assert!(!out.is_error, "{}", out.content);
        let n: u32 = t[1..].parse().unwrap();
        h.until_state_within(n, TaskState::Review, 90).await;
        until(&format!("{t}'s result"), || {
            h.journal()
                .iter()
                .any(|e| matches!(e, JournalEntry::TaskResult { task, .. } if *task == TaskId(n)))
        })
        .await;
    }
    let accept = |t: &'static str| async move {
        let out = h
            .tool("TaskReview", json!({"action": "accept", "task": t}))
            .await;
        assert!(!out.is_error, "{}", out.content);
        let n: u32 = t[1..].parse().unwrap();
        h.until_state_within(n, TaskState::Merged, 90).await;
        until("the merge to end", || h.sup.merging_for_tests().is_none()).await;
    };
    accept("t1").await;
    safe_point(h).await;
    assert!(matches!(held(h, 1), HoldReason::Flagged(_)));
    let out = revert(
        h.repo.store.clone(),
        h.lead.lock(),
        h.repo.harness.clone(),
        h.repo.repo.clone(),
        LandingId(1),
    )
    .await
    .unwrap();
    assert!(matches!(out, RevertOutcome::Reverted { .. }), "{out:?}");
    accept("t2").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_behind_one_reverted_outside_lands_at_the_next_safe_point() {
    // PR #51, Greptile round 4: the safe point reads the journal before deciding whether a
    // landing can run, so a landing settled from outside no longer blocks the next.
    let h = H::new(Opts::default()).await;
    held_then_reverted_outside_then_merged(&h).await;
    let ev = safe_point(&h).await;
    assert_eq!(state(&h, 2), LandingState::Landed, "{ev}");
    assert_eq!(user_file(&h, "b.txt").as_deref(), Some("x\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_behind_one_reverted_outside_lands_in_a_wait() {
    let h = H::new(Opts::default()).await;
    held_then_reverted_outside_then_merged(&h).await;
    let ev: String = h
        .next_events()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(state(&h, 2), LandingState::Landed, "{ev}");
    assert!(ev.contains("landing=\"L2\" state=\"landed\""), "{ev}");
}

// ---- scoped check of dd748ba ----

#[tokio::test(flavor = "multi_thread")]
async fn a_user_edit_merged_into_a_landed_file_reaches_the_integration_branch() {
    // F1: t1 changes line 2 of f.txt, the user line 5; the landing merges both into the
    // tree. The sync base takes t1's version of f.txt, so the next sync still carries the
    // user's line 5 to the integration branch (Ruling 33).
    let h = with_lines(Opts::default()).await;
    merge(&h, "t1", &[("f.txt", &lines_with(2, "two"))]).await;
    fs::write(h.repo.user.join("f.txt"), lines_with(5, "FIVE")).unwrap();
    safe_point(&h).await;
    assert_eq!(state(&h, 1), LandingState::Landed);
    let both = lines_with(2, "two").replace("5\n", "FIVE\n");
    assert_eq!(user_file(&h, "f.txt").as_deref(), Some(both.as_str()));
    h.router.sidekick("t2", writes_done("ok"));
    let s = h.add_step("more").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(
        blob_at(&h, &tip(&h), "f.txt").as_deref(),
        Some(both.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landing_run_that_panics_tells_the_lead() {
    // F2: a landing run that panics is logged and the lead is told once, with the landing's
    // real state (PR #51 Greptile): after its intent it is Interrupted, which needs
    // reconcile or a person; before it, still queued, and tried again.
    for after in [true, false] {
        let h = H::new(Opts::default()).await;
        merge(&h, "t1", &[("a.txt", "a\n")]).await;
        let once = Arc::new(AtomicBool::new(false));
        let hook: Box<dyn Fn() + Send + Sync> = Box::new(move || {
            if !once.swap(true, Ordering::SeqCst) {
                panic!("test: a landing run panics");
            }
        });
        if after {
            h.sup.landings().set_after_intent_for_tests(Some(hook));
        } else {
            h.sup.landings().set_before_intent_for_tests(Some(hook));
        }
        let ev = safe_point(&h).await;
        h.sup.landings().set_after_intent_for_tests(None);
        h.sup.landings().set_before_intent_for_tests(None);
        assert_eq!(ev.matches("could not run").count(), 1, "{ev}");
        if after {
            assert_eq!(state(&h, 1), LandingState::Interrupted);
            assert!(ev.contains("landing=\"L1\" state=\"interrupted\""), "{ev}");
            assert!(ev.contains("needs reconcile or a person"), "{ev}");
            assert!(!ev.contains("tried again"), "{ev}");
        } else {
            assert_eq!(state(&h, 1), LandingState::Queued);
            assert!(ev.contains("landing=\"L1\" state=\"queued\""), "{ev}");
            assert!(ev.contains("tried again at your next safe point"), "{ev}");
            // And it is: the next safe point lands it, with no second "could not run".
            let ev = safe_point(&h).await;
            assert_eq!(state(&h, 1), LandingState::Landed, "{ev}");
            assert!(!ev.contains("could not run"), "{ev}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gitlink_replaced_by_files_keeps_its_files_on_the_integration_branch() {
    // A gitlink approval cannot authorize writes into a nested repository.
    // Once it is an ordinary directory the sync base must not take d/x over
    // gitlink d, or the next snapshot would undo the merge (1578c01, G1).
    let repo = Repo::new();
    let d = repo.user.join("d");
    git(
        &repo.home,
        &repo.root,
        &["init", "-q", "-b", "main", d.to_str().unwrap()],
    );
    fs::write(d.join("inner.txt"), "inner\n").unwrap();
    git(&repo.home, &d, &["add", "-A"]);
    git(&repo.home, &d, &["commit", "-q", "-m", "inner"]);
    git(&repo.home, &repo.user, &["add", "d"]);
    git(
        &repo.home,
        &repo.user,
        &["commit", "-q", "-m", "submodule d"],
    );
    let h = H::try_new(repo, Opts::default()).await.unwrap();
    let base = tip(&h);
    assert!(
        h.repo
            .harness
            .ls_tree(&base)
            .unwrap()
            .iter()
            .any(|e| e.path == Path::new("d") && e.mode == 0o160000),
        "the fixture's gitlink d"
    );
    let name = format!("refs/fusor/test/{}/ungitlink", h.lead_id());
    let stream = format!(
        "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {base}\n\
         D \"d\"\nM 100644 inline \"d/x\"\ndata 2\nx\n\n"
    );
    h.repo.harness.fast_import(stream.as_bytes()).unwrap();
    let commit = h.repo.harness.resolve(&name).unwrap().unwrap();
    h.repo
        .harness
        .update_ref(h.sup.integration_ref(), &commit, Some(&base))
        .unwrap();
    journal_raw(
        &h,
        JournalEntry::MergeIntent {
            task: TaskId(9),
            tip_before: base.clone(),
            commit: commit.clone(),
            patch_id: "p".into(),
        },
    );
    let m = MergedEntry {
        task: TaskId(9),
        commit,
        tip_before: base,
        patch_id: "p".into(),
        flags: Vec::new(),
        holds: Vec::new(),
    };
    let id = h.sup.landings().enqueue_merge_for_tests(&m, StepId(1));
    safe_point(&h).await;
    assert!(matches!(held(&h, id.0), HoldReason::Flagged(_)));
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(
            out,
            LandingOutcome::Held {
                reason: HoldReason::WriteFailed { .. },
                ..
            }
        ),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "d/x"), None);
    assert_eq!(user_file(&h, "d/inner.txt").as_deref(), Some("inner\n"));
    fs::rename(d.join(".git"), h.repo.root.join("inner.git")).unwrap();
    let out = h
        .sup
        .landings()
        .resolve(id, Resolution::Apply, Resolver::User)
        .await
        .unwrap();
    assert!(
        matches!(out, LandingOutcome::Landed { ref not_landed, .. } if not_landed == &vec![PathBuf::from("d")]),
        "{out:?}"
    );
    assert_eq!(user_file(&h, "d/x").as_deref(), Some("x\n"));
    h.router.sidekick("t1", writes_done("ok"));
    let s = h.add_step("more").await;
    let out = h.start(&s, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    let entries = h.repo.harness.ls_tree(&tip(&h)).unwrap();
    assert!(
        entries.iter().any(|e| e.path == Path::new("d/x")),
        "d/x left the integration branch: {entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e.path == Path::new("d") && e.mode == 0o160000),
        "gitlink d came back: {entries:?}"
    );
}
