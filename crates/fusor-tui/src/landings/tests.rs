//! Held landings resolved from the chat: a real supervisor over a fixture repo, its lead and
//! sidekick each answered by a scripted provider, keys on a test terminal.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, HeldProvider};
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingId, LandingKind};
use fusor_protocol::task::{Flag, GitSha, ProtectedClass, TaskId, TaskKind};
use fusor_supervisor::Supervisor;
use fusor_supervisor::landing::{LandingInfo, LandingState};
use serde_json::json;

use crate::Chat;
use crate::panel::tests::{Fx, brief, call, delegate, delegating, fixture, journal, key, report};
use crate::tests::{chat, end, env, has};
use ratatui::backend::TestBackend;

/// A run whose one task writes `files` and whose lead accepts it, so it merges and its
/// landing runs while the lead waits. The sidekick is held until `go` releases it.
async fn run(
    fx: &Fx,
    files: &[(&str, &str)],
) -> (Chat<TestBackend>, Arc<Supervisor>, Arc<HeldProvider>) {
    let b = brief(TaskKind::Edit, "write the files", &["test -f done.txt"]);
    let mut lead = delegate(&b);
    lead.push(end("waiting for t1"));
    lead.push(call(
        "r1",
        "TaskReview",
        json!({"action": "accept", "task": "t1"}),
    ));
    // The merge, the landing and whatever the supervisor tells the lead of them.
    for i in 0..8 {
        lead.push(end(&format!("noted {i}")));
    }
    let mut side: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(i, (p, c))| {
            call(
                &format!("k{i}"),
                "Write",
                json!({"file_path": p, "content": c}),
            )
        })
        .collect();
    side.push(call("kr", "Report", report("wrote them")));
    let sidekick = Arc::new(HeldProvider::new(side));
    let (l, sup) = delegating(
        fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("write the files please");
    (c, sup, sidekick)
}

/// Releases the sidekick and pumps until a held landing's row shows.
async fn until_held(c: &mut Chat<TestBackend>, sidekick: &HeldProvider) {
    // One release per request: enough for every one of the sidekick's.
    for _ in 0..10 {
        sidekick.release();
    }
    c.pump_until(|c| {
        c.app.approvals.current().is_some()
            || c.app.landings.row().is_some_and(|r| r.contains(" held: "))
    })
    .await;
    if c.app.approvals.current().is_some() {
        c.app.pause();
        c.on_event(key(KeyCode::Char('y')));
        c.pump_until(|c| c.app.landings.row().is_some_and(|r| r.contains(" held: ")))
            .await;
    }
}

/// Waits for the resolve the last key started, and applies its outcome.
async fn resolved(c: &mut Chat<TestBackend>) {
    let done = tokio::time::timeout(
        Duration::from_secs(30),
        c.landings.as_mut().expect("delegating").next(),
    )
    .await
    .expect("the resolve finished")
    .expect("a resolve was running");
    c.on_resolved(done);
    c.draw().unwrap();
}

fn user_file(fx: &Fx, p: &str) -> Option<String> {
    fs::read_to_string(fx.user.join(p)).ok()
}

/// A build script holds the landing for its flag: the person sees one row naming why.
#[tokio::test(flavor = "multi_thread")]
async fn held_landing_shows_a_prompt_row() {
    let fx = fixture();
    let (mut c, _sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("L1 held: flagged: protected_path \"build.rs\""),
        "{shown}"
    );
    assert!(shown.contains("[v]iew [a]pply [r]evert [l]ater"), "{shown}");
    // Nothing landed yet.
    assert_eq!(user_file(&fx, "build.rs"), None);
    // `v` writes its reasons in full above.
    c.on_event(key(KeyCode::Char('v')));
    c.draw().unwrap();
    assert!(has(&c.committed(), "L1 (t1) held"), "{}", c.screen());
    assert!(has(&c.committed(), "build.rs"), "{}", c.screen());
    // `l` puts it off: the row goes and the person types freely; /land brings it back.
    c.on_event(key(KeyCode::Char('l')));
    c.draw().unwrap();
    assert!(!c.live_region().contains(" held: "), "{}", c.screen());
    c.type_str("a");
    assert_eq!(c.app.editor.text(), "a");
    c.app.editor.take();
    c.send("/land");
    c.poll_tasks();
    c.draw().unwrap();
    assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_lands_and_the_row_clears() {
    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    c.draw().unwrap();
    assert!(c.live_region().contains("L1: applying…"), "{}", c.screen());
    resolved(&mut c).await;
    assert_eq!(
        user_file(&fx, "build.rs").as_deref(),
        Some("fn main() {}\n")
    );
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        has(&c.committed(), "↳ L1 landed in your working tree"),
        "{}",
        c.screen()
    );
    assert!(!c.live_region().contains("L1"), "{}", c.screen());
    assert_eq!(sup.landings().list()[0].state, LandingState::Landed);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revert_asks_then_restores_the_tree() {
    let fx = fixture();
    let (mut c, sup, side) = run(
        &fx,
        &[("done.txt", "done\n"), ("build.rs", "fn main() {}\n")],
    )
    .await;
    until_held(&mut c, &side).await;
    c.app.pause();
    c.on_event(key(KeyCode::Char('r')));
    c.draw().unwrap();
    // It asks first, and nothing has run.
    let shown = c.live_region();
    assert!(shown.contains("revert L1?"), "{shown}");
    assert!(shown.contains("[y]es [n]o"), "{shown}");
    let reverted = |fx: &Fx, sup: &Supervisor| {
        journal(fx, sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::LandingReverted { .. }))
    };
    assert!(!reverted(&fx, &sup));
    // No goes back to the held row; typed keys do nothing while it asks.
    c.on_event(key(KeyCode::Char('n')));
    c.draw().unwrap();
    assert!(c.live_region().contains("L1 held: "), "{}", c.screen());
    c.on_event(key(KeyCode::Char('r')));
    c.on_event(key(KeyCode::Char('x')));
    assert!(c.app.editor.is_empty());
    c.on_event(key(KeyCode::Char('y')));
    resolved(&mut c).await;
    assert!(reverted(&fx, &sup));
    assert_eq!(sup.landings().list()[0].state, LandingState::Reverted);
    assert!(has(&c.committed(), "↳ L1 reverted"), "{}", c.screen());
    // The tree is as it was before the task: nothing of it, the person's files untouched.
    assert_eq!(user_file(&fx, "build.rs"), None);
    assert_eq!(user_file(&fx, "done.txt"), None);
    assert_eq!(user_file(&fx, "README.md").as_deref(), Some("hello\n"));
    assert!(!c.live_region().contains("L1"), "{}", c.screen());
    c.quit().await;
}

fn info(id: u32, task: u32, state: LandingState) -> LandingInfo {
    LandingInfo {
        id: LandingId(id),
        kind: LandingKind::Merge {
            task: TaskId(task),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state,
        flags: vec![],
        landed: vec![],
    }
}

#[tokio::test]
async fn land_command_lists_every_landing() {
    let e = env();
    let mut c = chat(crate::tests::launch(
        &e,
        Arc::new(FakeProvider::new(vec![])),
        None,
    ));
    let flag = Flag::ProtectedPath {
        path: "build.rs".into(),
        class: ProtectedClass::BuildScripts,
    };
    let mut held = info(
        2,
        2,
        LandingState::Held(HoldReason::Flagged(vec![flag.clone()])),
    );
    held.flags = vec![flag];
    c.app.delegating = true;
    c.app.on_landings(vec![
        info(1, 1, LandingState::Landed),
        held,
        info(
            3,
            3,
            LandingState::Held(HoldReason::TreeMoved {
                paths: vec![PathBuf::from("done.txt")],
                landed_paths: vec![],
            }),
        ),
        info(4, 4, LandingState::Reverted),
        info(5, 5, LandingState::Queued),
    ]);
    c.send("/land");
    let lines = c.committed();
    for want in [
        "landings (5):",
        "L1 (t1) landed",
        "L2 (t2) held: flagged: protected_path \"build.rs\"",
        "flag {",
        "L3 (t3) held: the tree changed under it at [\"done.txt\"]",
        "moved done.txt",
        "L4 (t4) reverted",
        "L5 (t5) queued",
    ] {
        assert!(has(&lines, want), "{want} in\n{}", c.screen());
    }
    // Sent nowhere: no session started.
    assert!(c.app.editor.is_empty());
    assert!(!c.app.busy);
    c.quit().await;
}

/// The person's own change moved the tree under the landing; once they move theirs aside,
/// apply takes a fresh snapshot and lands.
#[tokio::test(flavor = "multi_thread")]
async fn tree_moved_landing_can_be_applied_after_a_fresh_snapshot() {
    let fx = fixture();
    let (mut c, _sup, side) = run(&fx, &[("done.txt", "done\n")]).await;
    // The person writes the same file while the task works, after its checkout was made.
    c.pump_until(|c| {
        c.app
            .panel
            .lines(80, std::time::SystemTime::now())
            .iter()
            .any(|l| l.spans.iter().any(|s| s.content.contains("running")))
    })
    .await;
    fs::write(fx.user.join("done.txt"), "mine\n").unwrap();
    until_held(&mut c, &side).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(
        shown.contains("L1 held: the tree changed under it at [\"done.txt\"]"),
        "{shown}"
    );
    // Applied while the tree is still moved, it holds again and says so.
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert!(has(&c.committed(), "↳ L1 is still held"), "{}", c.screen());
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("mine\n"));
    // The person moves theirs aside: the next apply lands.
    fs::remove_file(fx.user.join("done.txt")).unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Char('a')));
    resolved(&mut c).await;
    assert_eq!(user_file(&fx, "done.txt").as_deref(), Some("done\n"));
    assert!(
        has(&c.committed(), "↳ L1 landed in your working tree: done.txt"),
        "{}",
        c.screen()
    );
    c.quit().await;
}

#[test]
fn a_row_that_appears_while_typing_waits_for_a_pause() {
    let mut v = super::LandingView::default();
    let held = info(
        1,
        1,
        LandingState::Held(HoldReason::TreeMoved {
            paths: vec![PathBuf::from("a")],
            landed_paths: vec![],
        }),
    );
    assert!(v.update(vec![held.clone()], Some(std::time::Instant::now())));
    let now = std::time::Instant::now();
    assert!(!v.takes_keys(true, now), "typing: the keys go to the draft");
    assert!(v.takes_keys(true, now + crate::approvals::PAUSE));
    assert!(!v.takes_keys(false, now + crate::approvals::PAUSE));
    // The same row again neither rings nor guards.
    assert!(!v.update(vec![held], None));
    let k = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    assert!(!v.on_key(k).0, "other keys go to the editor");
}
