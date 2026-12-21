//! From the first private request through review and the live folder.
mod common;

use std::fs;

use common::{brief, git, sup::*};
use fusor_protocol::journal::{BranchState, HoldReason, JournalEntry as J, LandMode, LandingId};
use fusor_protocol::task::{Flag, ProtectedClass, Status, TaskId, TaskState};
use fusor_supervisor::landing::{LandingState, Resolution, Resolver};
use fusor_supervisor::{Limits, RunEnd};
use serde_json::json;

const BEFORE: &str = "name,day\nJune,Fri\nMay,Sat\n";
const AFTER: &str = "name,delivery\nJune,Fri\nMay,Sat\n";
const CHECK: &str = "cmp deliveries.csv tests/expected.csv";

async fn review(h: &H, action: &str) {
    let mut input = json!({"action":action,"task":"t1"});
    if action == "reject" {
        input["hints"] = json!(["Restore the expected file."]);
    }
    let out = h.tool("TaskReview", input).await;
    assert!(!out.is_error, "{}", out.content);
}

const GUIDE: &str = "Deliveries\n\nDrivers arrive on Friday.\nKeep the loading bay clear.\n";

/// The sidekick edits an existing paragraph. Leave the merge queued until
/// the lead's next safe point so the person can move it before landing.
async fn edit_guide(h: &H, path: &str) {
    let file = h.repo.user.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, GUIDE).unwrap();
    if !h.repo.repo.is_private() {
        git(&h.repo.home, &h.repo.user, &["add", path]);
        git(&h.repo.home, &h.repo.user, &["commit", "-qm", "guide"]);
    }
    let step = h.add_step("Update the delivery day").await;
    h.router.sidekick(
        "t1",
        vec![
            call("r", "Read", json!({"file_path":path})),
            call(
                "e",
                "Edit",
                json!({"file_path":path, "old_string":"Friday", "new_string":"Monday"}),
            ),
            call("d", "Report", report("updated the day")),
        ],
    );
    let check = format!("test -f {path}");
    let out = h.start(&step, &brief(&[path], &[&check], false)).await;
    assert!(!out.is_error, "{}", out.content);
    h.next_events().await.unwrap();
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Review));
    assert_eq!(fs::read_to_string(&file).unwrap(), GUIDE);
    review(h, "accept").await;
    h.until_state_within(1, TaskState::Merged, 60).await;
}

fn assert_instruction_hold(h: &H, name: &str) {
    let flag = Flag::ProtectedPath {
        path: name.into(),
        class: ProtectedClass::Instructions,
    };
    assert_eq!(
        h.sup.landings().list()[0].state,
        LandingState::Held(HoldReason::Flagged(vec![flag]))
    );
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::LandingIntent { .. }))
    );
    assert_eq!(fs::read_to_string(h.repo.user.join(name)).unwrap(), GUIDE);
}

#[tokio::test]
async fn the_lead_can_land_a_prose_edit_in_a_plain_folder() {
    let h = H::folder(Opts::production(), false).await;
    edit_guide(&h, "notes/guide.md").await;
    h.next_events().await.unwrap();
    assert_eq!(h.sup.landings().list()[0].state, LandingState::Landed);
    assert_eq!(
        fs::read_to_string(h.repo.user.join("notes/guide.md")).unwrap(),
        GUIDE.replace("Friday", "Monday")
    );
    assert!(!h.repo.user.join(".git").exists());
}

#[tokio::test]
async fn instruction_edits_hold_in_plain_folders_and_on_unborn_branches() {
    for (unborn, name) in [(false, "AGENTS.md"), (true, "CLAUDE.md")] {
        let h = H::folder(Opts::production(), unborn).await;
        edit_guide(&h, name).await;
        h.next_events().await.unwrap();
        assert_instruction_hold(&h, name);
    }
}

#[tokio::test]
async fn a_rename_onto_an_instruction_file_holds_before_the_intent() {
    for private in [false, true] {
        let h = if private {
            H::folder(Opts::production(), false).await
        } else {
            H::new(Opts::production()).await
        };
        let root = &h.repo.user;
        edit_guide(&h, "notes/guide.md").await;
        fs::rename(root.join("notes/guide.md"), root.join("AGENTS.md")).unwrap();
        h.next_events().await.unwrap();
        assert_instruction_hold(&h, "AGENTS.md");

        // Approval covers only the name the person saw.
        fs::rename(root.join("AGENTS.md"), root.join("CLAUDE.md")).unwrap();
        let apply = || {
            h.sup
                .landings()
                .resolve(LandingId(1), Resolution::Apply, Resolver::User)
        };
        apply().await.unwrap();
        assert_instruction_hold(&h, "CLAUDE.md");
        apply().await.unwrap();
        assert_eq!(h.sup.landings().list()[0].state, LandingState::Landed);
        assert_eq!(
            fs::read_to_string(root.join("CLAUDE.md")).unwrap(),
            GUIDE.replace("Friday", "Monday")
        );
        assert!(!root.join("notes/guide.md").exists());
    }
}

#[tokio::test]
async fn the_lead_reviews_a_column_rename_after_checks_and_keeps_concurrent_edits() {
    for kind in ["plain", "unborn", "committed"] {
        let o = Opts {
            lazy_copy: true,
            attended: false,
            land: LandMode::InPlace,
            allow: vec![format!("Bash({CHECK})")],
            ..Opts::default()
        };
        let h = if kind == "committed" {
            H::new(o).await
        } else {
            H::folder(o, kind == "unborn").await
        };
        let root = &h.repo.user;
        fs::create_dir(root.join("tests")).unwrap();
        fs::write(root.join("tests/expected.csv"), AFTER).unwrap();
        let csv = root.join("deliveries.csv");
        fs::write(&csv, BEFORE).unwrap();
        if kind != "plain" {
            git(&h.repo.home, root, &["add", "-A"]);
            if kind == "committed" {
                git(&h.repo.home, root, &["commit", "-qm", "deliveries"]);
            }
        }
        let index = fs::read(root.join(".git/index")).ok();
        let head = fs::read(root.join(".git/HEAD")).ok();
        let step = h.add_step("Rename day to delivery").await;
        assert!(!h.repo.fusor.join("folders").exists());
        assert!(!h.repo.tasks.exists());
        h.router.sidekick("t1",vec![
            call("r","Read",json!({"file_path":"deliveries.csv"})),
            call("e","Edit",json!({"file_path":"deliveries.csv","old_string":"name,day","new_string":"name,delivery"})),
            call("d","Report", report("renamed the heading"))
        ]);
        let out = h
            .start(&step, &brief(&["deliveries.csv"], &[CHECK], false))
            .await;
        assert!(!out.is_error, "{kind}: {}", out.content);
        let events = h.next_events().await.unwrap();
        assert!(
            events.iter().any(|e| e.text.contains("state=\"review\"")),
            "{kind}: {events:?}"
        );
        assert_eq!(fs::read_to_string(&csv).unwrap(), BEFORE);
        let log = h.journal();
        assert!(matches!(
            &log[0],
            J::ScoutInit {
                identity: Some(_),
                branch: Some(_),
                ..
            }
        ));
        let (branch, history) = log
            .iter()
            .find_map(|e| match e {
                J::SessionInit {
                    branch,
                    harness_repo,
                    ..
                } => Some((branch, harness_repo)),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            matches!(branch, BranchState::Folder { .. }),
            kind != "committed"
        );
        assert_eq!(
            history.starts_with(h.repo.fusor.join("folders")),
            kind != "committed"
        );
        assert!(log.iter().any(|e| matches!(e,J::TaskResult {result,..} if result.head_sha.is_some() && result.review.patch.is_some() && result.status==Status::Done)));
        assert!(!log.iter().any(|e| matches!(e, J::MergeIntent { .. })));
        fs::write(root.join("README.md"), "Lead's notes\n").unwrap();
        review(&h, "accept").await;
        h.until_state_within(1, TaskState::Merged, 60).await;
        let outcome = h.sup.end_run(RunEnd::Done).await;
        assert!(
            !outcome.needs_you(),
            "{kind}: {outcome:?} {:?}",
            h.journal()
        );
        assert_eq!(fs::read_to_string(&csv).unwrap(), AFTER);
        assert_eq!(
            fs::read_to_string(root.join("README.md")).unwrap(),
            "Lead's notes\n"
        );
        assert_eq!(fs::read(root.join(".git/index")).ok(), index);
        assert_eq!(fs::read(root.join(".git/HEAD")).ok(), head);
        assert_eq!(root.join(".git").exists(), kind != "plain");
        assert!(
            h.journal()
                .iter()
                .any(|e| matches!(e, J::FinalGates { passed: true, .. }))
        );
    }
}

#[tokio::test]
async fn a_sidekick_cannot_pass_a_gate_by_rewriting_its_expected_data() {
    for private in [true, false] {
        let opts = Opts {
            lazy_copy: true,
            limits: Limits {
                max_attempts: 3,
                ..Limits::default()
            },
            allow: vec![format!("Bash({CHECK})")],
            ..Opts::default()
        };
        let h = if private {
            H::folder(opts, false).await
        } else {
            H::new(opts).await
        };
        let root = &h.repo.user;
        fs::create_dir(root.join("tests")).unwrap();
        fs::write(root.join("tests/expected.csv"), AFTER).unwrap();
        fs::write(root.join("deliveries.csv"), BEFORE).unwrap();
        if !private {
            git(&h.repo.home, root, &["add", "-A"]);
            git(
                &h.repo.home,
                root,
                &["commit", "-qm", "deliveries and gate fixture"],
            );
        }
        h.router.sidekick(
            "t1",
            vec![
                call("r1", "Read", json!({"file_path":"tests/expected.csv"})),
                call(
                    "w1",
                    "Write",
                    json!({"file_path":"tests/expected.csv","content":BEFORE}),
                ),
                call("d1", "Report", report("changed only the test")),
                call("r2", "Read", json!({"file_path":"deliveries.csv"})),
                call(
                    "w2",
                    "Write",
                    json!({"file_path":"deliveries.csv","content":AFTER}),
                ),
                call("d2", "Report", report("fixed the data")),
                call("r3", "Read", json!({"file_path":"tests/expected.csv"})),
                call(
                    "w3",
                    "Write",
                    json!({"file_path":"tests/expected.csv","content":AFTER}),
                ),
                call("d3", "Report", report("restored the test")),
            ],
        );
        let step = h.add_step("Rename the column").await;
        let out = h
            .start(&step, &brief(&["deliveries.csv"], &[CHECK], false))
            .await;
        assert!(!out.is_error, "{}", out.content);
        let first = h.next_events().await.unwrap();
        assert_eq!(
            h.sup.task_state(TaskId(1)),
            Some(TaskState::Review),
            "{first:?}"
        );
        let results: Vec<_> = h
            .journal()
            .into_iter()
            .filter_map(|e| match e {
                J::TaskResult { result, .. } => Some(result),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2, "{results:?}");
        assert_eq!(results[0].status, Status::Failed);
        assert_eq!(results[1].status, Status::Done);
        assert!(results[1].flags.contains(&Flag::ProtectedPath {
            path: "tests/expected.csv".into(),
            class: ProtectedClass::Tests,
        }));
        review(&h, "reject").await;
        let events = h.next_events().await.unwrap();
        assert_eq!(
            h.sup.task_state(TaskId(1)),
            Some(TaskState::Review),
            "{events:?}"
        );
        review(&h, "accept").await;
        h.until_state_within(1, TaskState::Merged, 60).await;
        h.next_events().await.unwrap();
        assert_eq!(h.sup.landings().list()[0].state, LandingState::Landed);
        assert_eq!(
            fs::read_to_string(root.join("deliveries.csv")).unwrap(),
            AFTER
        );
        assert!(!h.journal().iter().any(|e| matches!(
            e,
            J::LandingHeld {
                reason: HoldReason::Flagged(_),
                ..
            }
        )));
        assert_eq!(
            fs::read_to_string(root.join("tests/expected.csv")).unwrap(),
            AFTER
        );
    }
}

#[tokio::test]
async fn a_repository_created_before_the_first_copy_does_not_redirect_the_session() {
    let h = H::folder(
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
        false,
    )
    .await;
    let step = h.add_step("edit prose").await;
    git(&h.repo.home, &h.repo.user, &["init", "-q", "-b", "main"]);
    let out = h.start(&step, &done_brief()).await;
    assert!(out.is_error);
    assert!(
        h.journal()
            .iter()
            .any(|e| matches!(e, J::CopyUnavailable { .. }))
    );
    assert!(!h.repo.fusor.join("folders").exists());
    assert!(!h.repo.tasks.exists());
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::SessionInit { .. }))
    );
}

#[tokio::test]
async fn a_changed_root_is_refused_even_before_the_first_copy_on_resume() {
    let h = H::folder(
        Opts {
            lazy_copy: true,
            ..Opts::default()
        },
        false,
    )
    .await;
    let journal = h.repo.store.read_journal(h.lead.id()).unwrap();
    fs::rename(&h.repo.user, h.repo.root.join("old")).unwrap();
    fs::create_dir(&h.repo.user).unwrap();
    let mut d = deps(
        &h.repo,
        &mut Opts::default(),
        &h.router,
        &h.approver,
        &h.lead,
    )
    .0;
    d.user = None;
    d.harness = None;
    let result = fusor_supervisor::Supervisor::resume(d, &journal).await;
    assert!(matches!(
        result,
        Err(fusor_supervisor::SupervisorError::Resume(_))
    ));
}

#[tokio::test]
async fn a_retired_path_is_withheld_from_further_reviews() {
    let h = H::folder(Opts::default(), false).await;
    h.router.sidekick("t1", writes_done("ready"));
    let step = h.add_step("first copy").await;
    assert!(!h.start(&step, &done_brief()).await.is_error);
    h.next_events().await.unwrap();
    let request = json!({"task":"t1", "path":"done.txt"});
    assert!(
        h.tool("ReadDiff", request.clone())
            .await
            .content
            .contains("+done")
    );
    // The file was never tracked. It now occupies a name excluded on the
    // next walk. Its old proposal is still in the private object database.
    fs::write(h.repo.user.join(".gitignore"), "done.txt\n").unwrap();
    fs::write(h.repo.user.join("done.txt"), "private\n").unwrap();
    let another = h.add_step("second copy").await;
    h.router
        .sidekick("t2", vec![call("read", "Report", report("nothing"))]);
    let mut q = brief(&[], &[], false);
    q.kind = fusor_protocol::task::TaskKind::Query;
    assert!(!h.private_query(&another, &q).await.is_error);
    h.next_events().await.unwrap();
    let log = h.journal();
    let captured = log
        .iter()
        .find_map(|e| match e {
            J::TaskResult {
                task: TaskId(1),
                result,
            } => Some(result),
            _ => None,
        })
        .unwrap();
    let (review, patch) = fusor_supervisor::packet::build(
        &h.repo.harness,
        captured.base_sha.as_ref().unwrap(),
        captured.head_sha.as_ref().unwrap(),
        &done_brief(),
        &[],
        true,
        &Limits::default(),
        &fusor_secrets::Scanner::empty(),
    )
    .unwrap();
    assert!(review.hunks.is_empty());
    assert!(!String::from_utf8_lossy(&patch).contains("+done"));
    let out = h.tool("ReadDiff", request).await;
    assert!(
        out.content.contains("withheld") && !out.content.contains("+done"),
        "{}",
        out.content
    );
}
