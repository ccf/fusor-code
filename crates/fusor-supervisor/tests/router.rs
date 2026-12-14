//! Rules-only routing (plan 3, Task 11, Ruling P13): the router advises from the brief's
//! paths and file count, and `Delegate start` returns its advice against a delegation as a
//! tool error unless the lead gives a `reason`, which starts the task and journals the
//! override.

mod common;

use common::brief;
use common::sup::{H, Opts, writes_done};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{StepId, TaskId};
use fusor_supervisor::Limits;
use fusor_supervisor::profile;
use fusor_supervisor::router::{Advice, Router, RoutingRules};
use serde_json::json;

fn rules(globs: &[&str], max_files: Option<u32>) -> RoutingRules {
    RoutingRules {
        keep_on_lead: globs.iter().map(|g| (*g).to_owned()).collect(),
        max_files,
    }
}

#[test]
fn brief_touching_keep_on_lead_glob_is_advised_against() {
    let r = rules(&["**/auth/**", "*.lock"], None);
    let b = brief(&["src/lib.rs", "src/auth/login.rs"], &["true"], false);
    let Advice::KeepOnLead { why } = Router::advise(&b, &r) else {
        panic!("a brief touching src/auth/ should be kept on the lead");
    };
    assert!(why.contains("src/auth/login.rs"), "{why}");
    assert!(why.contains("**/auth/**"), "{why}");
    // A top-level match, and a glob that does not cross directories.
    let b = brief(&["auth/token.rs"], &["true"], false);
    assert!(matches!(Router::advise(&b, &r), Advice::KeepOnLead { .. }));
    let b = brief(&["Cargo.lock"], &["true"], false);
    assert!(matches!(Router::advise(&b, &r), Advice::KeepOnLead { .. }));
    let b = brief(&["vendor/Cargo.lock", "src/authors.rs"], &["true"], false);
    assert_eq!(Router::advise(&b, &r), Advice::Delegate);
    // No rules, no advice against.
    let b = brief(&["src/auth/login.rs"], &["true"], false);
    assert_eq!(
        Router::advise(&b, &RoutingRules::default()),
        Advice::Delegate
    );
}

#[test]
fn a_protected_directory_matches_itself_and_its_children() {
    for dir in ["auth", "security", "crypto", ".github/workflows"] {
        for path in [format!("src/{dir}"), dir.to_owned()] {
            assert_kept_by_all_levels(&path);
            assert_kept_by_all_levels(&format!("{path}/nested/file.rs"));
        }
    }
    let b = brief(
        &["src/author/list.rs", "docs/authoring.md"],
        &["true"],
        false,
    );
    assert_eq!(
        Router::advise(&b, &rules(&["**/auth/**"], None)),
        Advice::Delegate
    );
}

#[test]
fn a_protected_word_matches_in_any_path_component() {
    for path in [
        "secrets/keys.rs",
        "src/my_credentials/store/key.rs",
        "src/client_secret.rs",
    ] {
        assert_kept_by_all_levels(path);
    }
}

#[test]
fn routing_globs_ignore_ascii_case() {
    for path in [
        "src/Auth/login.rs",
        "src/SECRET.txt",
        "CredentialStore/key.rs",
    ] {
        assert_kept_by_all_levels(path);
    }
}

fn assert_kept_by_all_levels(path: &str) {
    let b = brief(&[path], &["true"], false);
    for p in profile::builtins() {
        for level in [profile::LevelName::Standard, profile::LevelName::Max] {
            assert!(
                matches!(
                    Router::advise(&b, &p.level(level).routing),
                    Advice::KeepOnLead { .. }
                ),
                "{} delegated {path}",
                p.label(level)
            );
        }
    }
}

#[test]
fn brief_over_max_files_is_advised_against() {
    let r = rules(&[], Some(2));
    let two = brief(&["a.rs", "b.rs"], &["true"], false);
    assert_eq!(Router::advise(&two, &r), Advice::Delegate);
    let three = brief(&["a.rs", "b.rs", "c.rs"], &["true"], false);
    let Advice::KeepOnLead { why } = Router::advise(&three, &r) else {
        panic!("three files are over a limit of two");
    };
    assert!(why.contains('3') && why.contains('2'), "{why}");
}

#[test]
fn builtin_levels_carry_routing_rules_that_compile() {
    for p in profile::builtins() {
        for level in [&p.levels.standard, &p.levels.max] {
            assert!(!level.routing.keep_on_lead.is_empty(), "{}", p.name);
            assert!(level.routing.invalid_globs().is_empty(), "{}", p.name);
        }
        // Max keeps more on the lead than Standard.
        assert!(p.levels.max.routing.max_files.is_some(), "{}", p.name);
        let b = brief(&["src/auth/session.rs"], &["true"], false);
        assert!(
            matches!(
                Router::advise(&b, &p.levels.standard.routing),
                Advice::KeepOnLead { .. }
            ),
            "{}",
            p.name
        );
    }
}

/// A harness whose level keeps `src/auth/**` on the lead.
async fn routed() -> H {
    H::new(Opts {
        limits: Limits {
            routing: rules(&["src/auth/**"], None),
            ..Limits::default()
        },
        ..Opts::default()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_without_reason_gets_advice_and_no_task() {
    let h = routed().await;
    let s = h.add_step("change the login check").await;
    let out = h
        .start(&s, &brief(&["src/auth/login.rs"], &["true"], false))
        .await;
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("src/auth/login.rs"), "{}", out.content);
    assert!(out.content.contains("`reason`"), "{}", out.content);
    assert!(out.content.contains("yourself"), "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), None);
    let j = h.journal();
    assert!(
        !j.iter().any(|e| matches!(
            e,
            JournalEntry::TaskClaimed { .. } | JournalEntry::RouterOverride { .. }
        )),
        "{j:#?}"
    );
    // A brief the rules do not touch starts as before.
    h.router.sidekick("t1", writes_done("did it"));
    let out = h.start(&s, &common::sup::done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.content, r#"{"task":"t1","state":"queued"}"#);
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_with_reason_starts_and_journals_override() {
    let h = routed().await;
    h.router.sidekick("t1", writes_done("did it"));
    let s = h.add_step("rename a helper in the login module").await;
    let b = brief(&["src/auth/login.rs"], &["test -f done.txt"], false);
    let out = h
        .tool(
            "Delegate",
            json!({"action": "start", "step": s, "brief": serde_json::to_value(&b).unwrap(),
                "reason": "a mechanical rename, no security logic changes"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.content, r#"{"task":"t1","state":"queued"}"#);
    let j = h.journal();
    let overrides: Vec<_> = j
        .iter()
        .filter_map(|e| match e {
            JournalEntry::RouterOverride {
                step,
                advice,
                reason,
            } => Some((step, advice, reason)),
            _ => None,
        })
        .collect();
    assert_eq!(overrides.len(), 1, "{j:#?}");
    let (step, advice, reason) = overrides[0];
    assert_eq!(*step, s.parse::<StepId>().unwrap());
    assert!(advice.contains("src/auth/login.rs"), "{advice}");
    assert_eq!(reason, "a mechanical rename, no security logic changes");
    // The override is journalled with the claim, just before it.
    let at = |f: fn(&JournalEntry) -> bool| j.iter().position(f).unwrap();
    assert_eq!(
        at(|e| matches!(e, JournalEntry::RouterOverride { .. })) + 1,
        at(|e| matches!(e, JournalEntry::TaskClaimed { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn delegate_tool_describes_reason_on_start() {
    let h = routed().await;
    let tools = h.sup.lead_tools();
    let spec = tools
        .iter()
        .find(|t| t.name() == "Delegate")
        .unwrap()
        .spec();
    assert_eq!(
        spec.input_schema["properties"]["reason"]["description"],
        "cancel: why; start: why you override routing advice"
    );
    assert!(
        spec.description.contains("routing advice"),
        "{}",
        spec.description
    );
}
