use super::*;
use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{PermissionMode, parse_rule};
use tempfile::TempDir;

#[test]
fn merge_display_fields_are_redacted_before_the_card_is_queued() {
    let scanner = Scanner::empty();
    let secret = ["AKIA", "FAKEEXAMPLE00000"].concat();
    let mut details = ApprovalDetails {
        merge: Some(MergeDetails {
            title: format!("Update {secret}"),
            other_files: vec![format!("{secret}/done.txt")],
            files: vec![MergeFile {
                path: format!("{secret}/build.rs"),
                causes: vec![MergeCause::InTreeProgram(secret.clone())],
                before_mode: Some(0o100644),
                after_mode: Some(0o100755),
                diff: MergeDiff::Text {
                    before: format!("before {secret}"),
                    after: format!("after {secret}"),
                },
            }],
        }),
        ..Default::default()
    };
    details.redact(&scanner, "");
    let text = format!("{:?}", details.merge.unwrap());
    assert!(!text.contains(&secret), "{text}");
    assert_eq!(text.matches("[redacted: aws_access_key_id]").count(), 6);
}

fn policy() -> (TempDir, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("repo");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let p = Policy::new(
        PermissionMode::Default,
        false,
        &root,
        &base,
        &base.join(".fusor"),
    );
    (dir, p)
}

fn details(policy: &Policy, tool: &str, input: serde_json::Value) -> ApprovalDetails {
    let call = ToolCall {
        tool,
        input: &input,
        cwd: &policy.project_root,
    };
    let Decision::Ask { reason, .. } = evaluate(policy, &call) else {
        panic!("expected question about {input}")
    };
    ApprovalDetails::for_call(policy, &call, &reason)
}

fn command(policy: &Policy, text: &str) -> ApprovalDetails {
    details(policy, "Bash", json!({"command": text}))
}

fn in_session(p: &Policy, overlay: &PolicyOverlay, text: &str) -> ApprovalCoverage {
    let policy = overlay.apply(p, None);
    let call = ToolCall {
        tool: "Bash",
        input: &json!({"command":text}),
        cwd: &policy.project_root,
    };
    let Decision::Ask { reason, .. } = evaluate(&policy, &call) else {
        panic!("expected question about {text}")
    };
    let grants = Some((overlay, GrantScope::Session));
    ApprovalDetails::describe(&policy, Some(&policy), None, &call, &reason, grants, None).coverage
}

fn repeat(policy: &Policy, text: &str) -> Decision {
    evaluate(
        policy,
        &ToolCall {
            tool: "Bash",
            input: &json!({"command":text}),
            cwd: &policy.project_root,
        },
    )
}

#[test]
fn a_new_rule_for_a_part_allowed_only_by_settings_needs_unnamed_coverage() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: "/".into(),
    };
    p.allow
        .push(parse_rule("Bash(make lint)", origin.clone()).unwrap());
    p.ask
        .push(parse_rule("Bash(mkdir output)", origin).unwrap());
    let line = "make lint && touch marker && mkdir output";
    let overlay = PolicyOverlay::new();
    let card = in_session(&p, &overlay, line);
    overlay.add_exact(line, GrantScope::Session).unwrap();
    p.allow.clear();
    assert!(matches!(repeat(&p, "make lint"), Decision::Ask { .. }));
    assert_eq!(
        repeat(&overlay.apply(&p, None), "make lint"),
        Decision::Allow
    );
    assert_eq!(card, ApprovalCoverage::Unnamed);
}

#[test]
fn a_read_only_part_or_a_grant_already_held_keeps_the_names() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.allow
        .push(parse_rule("Bash(pwd)", origin.clone()).unwrap());
    p.ask
        .push(parse_rule("Bash(mkdir output)", origin).unwrap());
    let overlay = PolicyOverlay::new();
    overlay.add_exact("make lint", GrantScope::Session).unwrap();
    assert_eq!(
        in_session(
            &p,
            &overlay,
            "pwd && make lint && touch marker && mkdir output"
        ),
        ApprovalCoverage::Partial {
            covered: vec!["touch".into()],
            still_ask: vec!["mkdir".into()],
        }
    );
}

#[test]
fn a_matching_settings_rule_does_not_hide_a_new_unwrapped_grant() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::Flag,
        base_dir: "/".into(),
    };
    p.allow
        .push(parse_rule("Bash(make lint)", origin.clone()).unwrap());
    p.ask
        .push(parse_rule("Bash(touch guarded)", origin).unwrap());
    let line = "timeout 10 make lint && touch marker && touch guarded";
    let overlay = PolicyOverlay::new();
    let card = in_session(&p, &overlay, line);
    let saved = overlay.add_exact(line, GrantScope::Session).unwrap();
    assert_eq!(saved[0], p.allow[0]);
    p.allow.clear();
    assert!(matches!(repeat(&p, "make lint"), Decision::Ask { .. }));
    assert_eq!(
        repeat(&overlay.apply(&p, None), "make lint"),
        Decision::Allow
    );
    assert_eq!(card, ApprovalCoverage::Stripped);
}

#[test]
fn a_redirect_on_an_already_granted_ask_keeps_the_new_grant() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask
        .push(parse_rule("Bash(touch guarded)", origin).unwrap());
    let overlay = PolicyOverlay::new();
    overlay
        .add_exact("touch guarded && mkdir first", GrantScope::Session)
        .unwrap();
    let line = "touch guarded > /dev/null && mkdir second";
    let card = in_session(&p, &overlay, line);
    overlay.add_exact(line, GrantScope::Session).unwrap();
    assert_eq!(overlay.grants().len(), 3);
    let after = overlay.apply(&p, None);
    assert!(matches!(
        repeat(&after, "touch guarded > /dev/null"),
        Decision::Ask { .. }
    ));
    assert_eq!(repeat(&after, "mkdir second"), Decision::Allow);
    assert_eq!(card, ApprovalCoverage::Unnamed);
}

#[test]
fn a_descriptor_redirect_keeps_a_useful_partial_grant() {
    let (_dir, p) = policy();
    let line = "tee report.txt 2>&1 && git push";
    let overlay = PolicyOverlay::new();
    overlay.add_exact(line, GrantScope::Session).unwrap();
    let after = overlay.apply(&p, None);
    assert_eq!(repeat(&after, "tee report.txt 2>&1"), Decision::Allow);
    assert!(matches!(repeat(&after, "git push"), Decision::Ask { .. }));
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
}

#[test]
fn a_wrapped_command_and_a_still_asking_command_cannot_both_be_named_make() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask.push(parse_rule("Bash(make test)", origin).unwrap());
    assert_eq!(
        command(&p, "make && make test").coverage,
        ApprovalCoverage::Unnamed
    );
    // A second make can also be ambiguous when one part already runs.
    p.allow
        .push(parse_rule("Bash(make lint)", p.ask[0].origin.clone()).unwrap());
    assert_eq!(
        command(&p, "make lint && make && git push").coverage,
        ApprovalCoverage::Unnamed
    );
    let line = "timeout 10 make && make test";
    let overlay = PolicyOverlay::new();
    overlay.add_exact(line, GrantScope::Session).unwrap();
    let after = overlay.apply(&p, None);
    assert_eq!(repeat(&after, "make"), Decision::Allow);
    assert!(matches!(repeat(&after, "make test"), Decision::Ask { .. }));
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
}

#[test]
fn reasons_match_the_deciding_policy_and_pick_only_a_certain_part() {
    let (_dir, mut policy) = policy();
    let parts = "git push origin retry-backoff && ./deploy.sh --env staging";
    let got = command(&policy, parts);
    assert_eq!(got.cause, ApprovalCause::DeniedClass("git push"));
    assert_eq!(got.name, "git push");
    assert_eq!(got.part, Some(0));
    assert!(got.multiple);
    assert_eq!(
        got.explanation(""),
        "git push always asks first. It sends your commits to a remote."
    );
    assert_eq!(
        got.coverage,
        ApprovalCoverage::Partial {
            covered: vec!["./deploy.sh".into()],
            still_ask: vec!["git push".into()]
        }
    );
    assert!(policy.allow.is_empty());
    assert_eq!(command(&policy, "pwd && make lint").part, Some(1));
    assert_eq!(command(&policy, "make lint && make lint").part, None);
    assert_eq!(
        command(&policy, "make lint").explanation(""),
        "No rule of yours covers make, so Fusor asks you."
    );
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: policy.project_root.clone(),
    };
    policy
        .ask
        .push(parse_rule("Bash(make *)", origin.clone()).unwrap());
    let got = command(&policy, "make lint");
    assert_eq!(
        got.explanation(""),
        "Your rule Bash(make *) asks about make."
    );
    assert_eq!(got.coverage, ApprovalCoverage::None);
    let got = command(&policy, "git push && make test");
    assert_eq!(got.part, Some(1));
    assert_eq!(got.cause, ApprovalCause::Rule("Bash(make *)".into()));
    assert_eq!(got.coverage, ApprovalCoverage::None);
    policy
        .allow
        .push(parse_rule("Bash(./deploy.sh *)", origin).unwrap());
    assert_eq!(command(&policy, parts).coverage, ApprovalCoverage::None);
}

#[test]
fn no_specific_cause_or_lasting_offer_on_disagreement() {
    let (_dir, policy) = policy();
    let call = ToolCall {
        tool: "Bash",
        input: &json!({"command":"make test"}),
        cwd: &policy.project_root,
    };
    for reason in [
        "`make test` is in the Denied class (git push)",
        "`make test` matches the ask rule Bash(make *)",
        "a different question",
    ] {
        let got = ApprovalDetails::for_call(&policy, &call, reason);
        assert_eq!(got.explanation(reason), reason);
        assert_eq!(got.part, None);
        assert_eq!(got.coverage, ApprovalCoverage::None);
    }
    for text in [
        "make $target",
        "make 'a b'",
        "git push",
        "sudo pwd",
        "bash -c 'pwd'",
    ] {
        assert_eq!(
            command(&policy, text).coverage,
            ApprovalCoverage::None,
            "{text}"
        );
    }
}

#[test]
fn every_denied_class_has_a_distinct_plain_explanation() {
    for class in [
        "git push",
        "force operation",
        "deploy tool",
        "a Denied-class tool among more words than are judged",
        "a script that cannot all be judged",
        "a variable name with a subscript Bash evaluates as code",
        "git with a global option the policy does not know",
        "git subcommand the policy does not know (it may be an alias)",
        "git config that writes a key outside the safe list, opens an editor, or cannot be read",
        "a git option that runs a command",
        "a variable that makes a program run an editor, pager or other program",
        "a command run as another user",
        "keystrokes typed into a terminal, whose shell runs them",
    ] {
        let details = ApprovalDetails {
            cause: ApprovalCause::DeniedClass(class),
            name: "cmd".into(),
            ..Default::default()
        };
        let explanation = details.explanation("unchanged");
        assert!(
            explanation.contains("cmd") && explanation.ends_with('.'),
            "{class}: {explanation}"
        );
    }
    let unknown = ApprovalDetails {
        cause: ApprovalCause::DeniedClass("future class"),
        ..Default::default()
    };
    assert_eq!(unknown.explanation("original"), "original");
}

#[test]
fn file_causes_respect_links_and_the_policy_reason() {
    let (_dir, policy) = policy();
    let edit = |name: &str| details(&policy, "Edit", json!({"file_path":name})).cause;
    assert_eq!(edit("src/retry.rs"), ApprovalCause::Edit);
    assert_eq!(edit(".git/config"), ApprovalCause::Protected);
    assert_eq!(edit("../outside"), ApprovalCause::Outside);
    std::os::unix::fs::symlink(&policy.home, policy.project_root.join("link")).unwrap();
    assert_eq!(edit("link/outside"), ApprovalCause::Outside);
    assert_eq!(edit("a is a protected path"), ApprovalCause::Edit);
}

#[test]
fn a_worker_cannot_promise_its_path_limit_applies_to_the_lead() {
    let (_dir, lead) = policy();
    let mut worker = lead.clone();
    worker.worker = Some(fusor_policy::WorkerLimits {
        task_dir: worker.project_root.clone(),
        never_write: vec![],
        toolchain_dirs: vec![],
    });
    let outside = "cargo test --manifest-path /tmp/demo/Cargo.toml";
    let line = format!("cargo test && {outside}");
    let grant = PolicyOverlay::new();
    grant.add_exact(&line, GrantScope::Session).unwrap();
    let input = json!({"command":outside});
    let call = ToolCall {
        tool: "Bash",
        input: &input,
        cwd: &lead.project_root,
    };
    assert_eq!(evaluate(&grant.apply(&lead, None), &call), Decision::Allow);
    assert!(matches!(
        evaluate(&grant.apply(&worker, None), &call),
        Decision::Ask { .. }
    ));
    assert_eq!(command(&worker, outside).coverage, ApprovalCoverage::None);
    assert_eq!(command(&worker, &line).coverage, ApprovalCoverage::Unnamed);

    let Decision::Ask { reason, .. } = evaluate(&worker, &call) else {
        panic!("expected the worker to ask")
    };
    let with_lead = |lead: &Policy| {
        ApprovalDetails::describe(
            &worker,
            Some(&worker),
            None,
            &call,
            &reason,
            None,
            Some(lead),
        )
        .coverage
    };
    assert_eq!(
        with_lead(&lead),
        ApprovalCoverage::LeadOnly { stripped: false }
    );
    assert_eq!(with_lead(&grant.apply(&lead, None)), ApprovalCoverage::None);
    let mut takeover = lead.clone();
    takeover
        .extra_write_roots
        .push(lead.home.join("tasks/t2/work"));
    assert_eq!(with_lead(&takeover), ApprovalCoverage::Unnamed);
}

#[test]
fn an_unlocated_command_keeps_a_useful_grant() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask.push(parse_rule("Bash(make verify)", origin).unwrap());
    let line = "LANG=C make lint; make verify";
    let grant = PolicyOverlay::new();
    grant.add_exact(line, GrantScope::Session).unwrap();
    let after = grant.apply(&p, None);
    assert_eq!(repeat(&after, "make lint"), Decision::Allow);
    assert!(matches!(
        repeat(&after, "make verify"),
        Decision::Ask { .. }
    ));
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
    assert_eq!(
        command(&p, "make lint; make verify").coverage,
        ApprovalCoverage::Unnamed
    );
}

#[test]
fn long_lists_use_unnamed_coverage_above_the_naming_limit() {
    let (_dir, p) = policy();
    let make = |n| {
        (0..n)
            .map(|i| format!("make {i:04}"))
            .collect::<Vec<_>>()
            .join(" && ")
    };
    assert_eq!(command(&p, &make(32)).coverage, ApprovalCoverage::All);
    assert_eq!(command(&p, &make(33)).coverage, ApprovalCoverage::Unnamed);
}

#[test]
fn deletion_checks_the_directory_holding_the_entry() {
    let (_dir, p) = policy();
    let target = p.project_root.join("notes.txt");
    std::fs::write(&target, "keep").unwrap();
    let outside = p.home.join("alias");
    std::os::unix::fs::symlink(&target, &outside).unwrap();
    let classify = |name: &str| {
        let reason = format!("Edit changes {}", p.project_root.join(name).display());
        let input = json!({"type":"delete_file","path":name});
        ApprovalDetails::for_call(
            &p,
            &ToolCall {
                tool: "apply_patch",
                input: &input,
                cwd: &p.project_root,
            },
            &reason,
        )
        .cause
    };
    assert_eq!(classify("../alias"), ApprovalCause::Outside);
    std::os::unix::fs::symlink(&outside, p.project_root.join("local")).unwrap();
    assert_eq!(classify("local"), ApprovalCause::Edit);
    assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
}

#[test]
fn deleting_a_symlink_in_work_leaves_its_outside_target_alone() {
    let (_dir, mut p) = policy();
    p.worker = Some(fusor_policy::WorkerLimits {
        task_dir: p.home.clone(),
        never_write: vec![],
        toolchain_dirs: vec![],
    });
    p.project_root = p.home.join("work");
    std::fs::create_dir(&p.project_root).unwrap();
    let target = p.home.join("real.txt");
    std::fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, p.project_root.join("alias")).unwrap();
    // The patch tool presents a deletion to policy as an Edit.
    let call = ToolCall {
        tool: "Edit",
        input: &json!({"file_path":"alias"}),
        cwd: &p.project_root,
    };
    let Decision::Ask { reason, .. } = evaluate(&p, &call) else {
        panic!("expected a question about the outside target");
    };
    assert!(reason.ends_with("outside the task's work directory"));
    assert_eq!(
        ApprovalDetails::for_call(&p, &call, &reason).cause,
        ApprovalCause::Outside
    );
    let deletion = ToolCall {
        tool: "apply_patch",
        input: &json!({"type":"delete_file","path":"alias"}),
        ..call
    };
    assert_eq!(
        ApprovalDetails::for_call(&p, &deletion, &reason).cause,
        ApprovalCause::Edit
    );
}

#[test]
fn only_a_plain_push_says_it_sends_commits() {
    let (_dir, p) = policy();
    for line in [
        "git push --delete origin obsolete",
        "git push --dry-run origin main",
        "git push origin :old",
        "git push origin +a:b",
    ] {
        let got = command(&p, line);
        assert_eq!(
            got.explanation(""),
            "git push always asks first. It can change a remote.",
            "{line}"
        );
    }
}

#[test]
fn the_command_range_is_built_with_the_sentence() {
    let (_dir, p) = policy();
    let details = command(&p, "EDITOR=vi F");
    let (sentence, range) = details.explanation_with_name("original");
    let range = range.unwrap();
    assert_eq!(&sentence[range.clone()], "F");
    assert_eq!(&sentence[..range.start], "Fusor asks first because this ");
}

#[test]
fn a_global_git_option_is_not_a_plain_push() {
    let (_dir, p) = policy();
    let got = command(&p, "git -C . push origin main");
    assert_eq!(
        got.explanation(""),
        "git push always asks first. It can change a remote."
    );
}

#[test]
fn a_quoted_program_name_is_not_a_git_subcommand() {
    let (_dir, p) = policy();
    assert!(!command(&p, "'git push'").plain_push);
}

#[test]
fn an_exact_rule_that_never_matches_cannot_offer_a_grant_on_its_own() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.allow
        .push(parse_rule("Bash(touch marker)", origin).unwrap());
    for line in [
        "git reflog",
        "git reflog expire --all",
        "git reflog expire --all && touch marker",
        "git push && git reflog expire --all",
        "git reflog expire --all; git push",
    ] {
        let trial = PolicyOverlay::new();
        let rules = trial.add_exact(line, GrantScope::Session).unwrap();
        let parts = split_commands(line).unwrap();
        let reflog = parts.iter().find(|p| p.argv[1] == "reflog").unwrap();
        assert!(
            !rules
                .iter()
                .any(|r| r.matches_command(reflog, RuleKind::Allow))
        );
        assert_eq!(command(&p, line).coverage, ApprovalCoverage::None, "{line}");
    }
    assert_eq!(
        command(&p, "git reflog expire --all && make").coverage,
        ApprovalCoverage::Unnamed
    );
}

#[test]
fn permission_for_an_unsplittable_line_does_not_claim_separate_checks() {
    let (_dir, p) = policy();
    let line = "LANG=C make lint; make verify";
    let grant = PolicyOverlay::new();
    grant.add_exact(line, GrantScope::Session).unwrap();
    assert_eq!(repeat(&grant.apply(&p, None), line), Decision::Allow);
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
    assert_eq!(
        command(&p, "make lint; make verify").coverage,
        ApprovalCoverage::Unnamed
    );
}

#[test]
fn long_grants_are_tried_only_through_256_parts() {
    let (_dir, p) = policy();
    let line = |n: usize| vec!["make check"; n].join(" && ");
    assert_eq!(command(&p, &line(256)).coverage, ApprovalCoverage::Unnamed);
    assert_eq!(command(&p, &line(257)).coverage, ApprovalCoverage::None);
}

#[test]
fn an_inexact_grant_is_not_offered_for_a_long_line() {
    let (_dir, p) = policy();
    let line = format!("{} && make $target", ["make check"; 32].join(" && "));
    assert!(
        PolicyOverlay::new()
            .add_exact(&line, GrantScope::Session)
            .is_err()
    );
    assert_eq!(command(&p, &line).coverage, ApprovalCoverage::None);
}

#[test]
fn no_grant_for_a_single_command_that_would_ask_again() {
    let (_dir, p) = policy();
    let line = "git fetch https://example.invalid/repo";
    let trial = PolicyOverlay::new();
    trial.add_exact(line, GrantScope::Session).unwrap();
    assert!(matches!(
        repeat(&trial.apply(&p, None), line),
        Decision::Ask { .. }
    ));
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::None);
}

#[test]
fn git_names_agree_between_why_and_coverage() {
    let (_dir, p) = policy();
    for (first, name) in [
        ("git lfs push origin main", "git lfs push"),
        ("git -C . push origin main", "git push"),
        (
            "git subtree push --prefix a origin main",
            "git subtree push",
        ),
        ("git subtree -P src push origin main", "git subtree push"),
        (
            "git subtree -P push -qb split push origin main",
            "git subtree",
        ),
        ("git subtree -qP crates push origin main", "git subtree"),
        ("git subtree --pre crates push origin main", "git subtree"),
        (
            "git subtree -q --debug --no-squash -P split push origin main",
            "git subtree push",
        ),
        (
            "git subtree --prefix src --annotate tag -b b --onto base push origin main",
            "git subtree push",
        ),
        (
            "git subtree -Psrc --branch b --rejoin -m msg push origin main",
            "git subtree push",
        ),
        (
            "git subtree --prefix=src --rejoin --message msg -S push origin main",
            "git subtree push",
        ),
        ("git send-pack origin main", "git send-pack"),
    ] {
        let got = command(&p, &format!("{first} && make lint"));
        assert_eq!(got.name, name, "{first}");
        let (why, range) = got.explanation_with_name("");
        assert_eq!(&why[range.unwrap()], name, "{first}");
        assert_eq!(
            got.coverage,
            ApprovalCoverage::Partial {
                covered: vec!["make".into()],
                still_ask: vec![name.into()],
            },
            "{first}"
        );
    }
}

#[test]
fn a_quoted_separator_never_substitutes_a_guess_for_a_repeat() {
    let (_dir, p) = policy();
    for (tail, expected) in [
        (
            "timeout 10 make lint",
            ApprovalCoverage::Partial {
                covered: vec!["make lint".into()],
                still_ask: vec![],
            },
        ),
        ("git reflog", ApprovalCoverage::None),
    ] {
        let line = format!("echo 'a|b' && {tail}");
        let trial = PolicyOverlay::new();
        trial.add_exact(&line, GrantScope::Session).unwrap();
        let repeat = repeat(&trial.apply(&p, None), &line);
        if expected == ApprovalCoverage::None {
            assert!(matches!(repeat, Decision::Ask { .. }));
        } else {
            assert_eq!(repeat, Decision::Allow);
        }
        assert_eq!(command(&p, &line).coverage, expected, "{line}");
    }
}

#[test]
fn an_unnamed_role_grant_must_not_silently_strip_a_wrapper() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask
        .push(parse_rule("Bash(touch guarded)", origin).unwrap());
    for line in [
        "timeout 10 make lint",
        "touch guarded && timeout 10 make lint",
    ] {
        let call = ToolCall {
            tool: "Bash",
            input: &json!({"command":line}),
            cwd: &p.project_root,
        };
        let Decision::Ask { reason, .. } = evaluate(&p, &call) else {
            panic!("expected question about {line}")
        };
        let role = Some(PermissionMode::BypassPermissions);
        let facts = ApprovalDetails::describe(&p, Some(&p), role, &call, &reason, None, None);
        assert_eq!(facts.coverage, ApprovalCoverage::Stripped, "{line}");
    }
}

#[test]
fn a_wrapped_command_already_granted_for_the_session_does_not_hide_a_new_grant() {
    let (_dir, p) = policy();
    let overlay = PolicyOverlay::new();
    overlay.add_exact("make lint", GrantScope::Session).unwrap();
    assert_eq!(
        in_session(&p, &overlay, "timeout 10 make lint && touch marker"),
        ApprovalCoverage::All
    );
    assert_eq!(
        in_session(
            &p,
            &overlay,
            "timeout 10 make lint && touch marker && git push"
        ),
        ApprovalCoverage::Unnamed
    );
    assert_eq!(overlay.grants().len(), 1);
    assert_eq!(
        in_session(&p, &overlay, "timeout 10 make lint && git push"),
        ApprovalCoverage::None
    );
}

#[test]
fn a_single_command_names_the_rule_without_redirects_or_assignments() {
    let (_dir, p) = policy();
    for line in [
        "tee report.txt < one.txt",
        "tee report.txt > /dev/null",
        "tee report.txt 2>&1",
        "LANG=C tee report.txt",
    ] {
        assert_eq!(
            command(&p, line).coverage,
            ApprovalCoverage::Partial {
                covered: vec!["tee report.txt".into()],
                still_ask: vec![],
            },
            "{line}"
        );
    }
}

#[test]
fn a_redirect_is_not_a_limit_on_the_saved_rule() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask
        .push(parse_rule("Bash(tee audit.txt)", origin).unwrap());
    let line = "tee report.txt < one.txt && tee audit.txt < one.txt";
    let trial = PolicyOverlay::new();
    let rules = trial.add_exact(line, GrantScope::Session).unwrap();
    assert_eq!(rules[0].spec.as_deref(), Some("tee report.txt"));
    let after = trial.apply(&p, None);
    assert_eq!(repeat(&after, "tee report.txt < two.txt"), Decision::Allow);
    assert!(matches!(
        repeat(&after, "tee audit.txt < one.txt"),
        Decision::Ask { .. }
    ));
    // The second rule drops a redirect too, but its part still asks.
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
    assert_eq!(
        command(&p, "tee report.txt < one.txt && tee audit.txt").coverage,
        ApprovalCoverage::Stripped
    );
    for line in [
        "tee report.txt < one.txt; touch marker",
        "echo 'a&b' && timeout 10 make lint && tee audit.txt",
    ] {
        assert_eq!(
            command(&p, line).coverage,
            ApprovalCoverage::Stripped,
            "{line}"
        );
    }
}

#[test]
fn a_grant_warns_about_a_wrapper_it_cannot_name() {
    let (_dir, mut p) = policy();
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.allow.push(parse_rule("Bash(pwd)", origin).unwrap());
    for line in [
        "timeout 10 make lint; touch marker".into(),
        format!(
            "{} && timeout 10 make lint",
            ["touch marker"; 32].join(" && ")
        ),
        "timeout 10 pwd && touch marker".into(),
    ] {
        assert_eq!(
            command(&p, &line).coverage,
            ApprovalCoverage::Stripped,
            "{line}"
        );
    }
}

#[test]
fn a_quoted_separator_keeps_a_useful_grant_and_names_stripped_wrappers() {
    let (_dir, mut p) = policy();
    let check = |p: &Policy, tail: &str| {
        command(p, &format!("grep -E 'TODO|FIXME' README.md && {tail}")).coverage
    };
    assert_eq!(check(&p, "make lint"), ApprovalCoverage::Unnamed);
    assert_eq!(check(&p, "git push origin x"), ApprovalCoverage::None);
    assert_eq!(
        check(&p, "make lint && timeout 10 touch marker"),
        ApprovalCoverage::Partial {
            covered: vec!["make".into(), "touch marker".into()],
            still_ask: vec![],
        }
    );
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask
        .push(parse_rule("Bash(make lint)", origin.clone()).unwrap());
    assert_eq!(check(&p, "make lint"), ApprovalCoverage::None);
    p.allow
        .push(parse_rule("Bash(touch marker)", origin).unwrap());
    assert_eq!(
        check(&p, "make lint && touch marker"),
        ApprovalCoverage::None
    );
}

#[test]
fn stripped_names_need_a_distinct_command_that_would_actually_stop_asking() {
    let (_dir, p) = policy();
    for line in [
        "timeout 10 pwd",
        "timeout 10 make 'lint;' && make lint",
        "timeout 10 make 'x|cat' && make x",
        "timeout 10 'LANG=C' make lint && make lint",
        "timeout 10 make lint && make lint",
        "LANG=C make lint && make lint",
        "make lint 2>&1 && make lint",
    ] {
        let trial = PolicyOverlay::new();
        trial.add_exact(line, GrantScope::Session).unwrap();
        assert_eq!(
            repeat(&trial.apply(&p, None), line),
            Decision::Allow,
            "{line}"
        );
        assert_eq!(
            command(&p, line).coverage,
            ApprovalCoverage::Stripped,
            "{line}"
        );
    }
}

#[test]
fn the_saved_command_must_also_run_without_the_wrapper_to_name_it() {
    let (_dir, p) = policy();
    let line = "timeout 10 time --version";
    let trial = PolicyOverlay::new();
    let rules = trial.add_exact(line, GrantScope::Session).unwrap();
    assert_eq!(rules[0].spec.as_deref(), Some("time --version"));
    let after = trial.apply(&p, None);
    assert_eq!(repeat(&after, line), Decision::Allow);
    assert!(matches!(
        repeat(&after, "time --version"),
        Decision::Ask { .. }
    ));
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
}

#[test]
fn a_covered_wrapper_names_the_exact_grant_only_when_all_questions_stop() {
    let (_dir, p) = policy();
    let line = "git push origin x && timeout 10 make lint";
    assert_eq!(command(&p, line).coverage, ApprovalCoverage::Stripped);
    assert_eq!(
        command(&p, "timeout 10 make lint").coverage,
        ApprovalCoverage::Partial {
            covered: vec!["make lint".into()],
            still_ask: vec![],
        }
    );
}

#[test]
fn a_grant_cannot_silently_allow_the_command_inside_a_wrapper_that_still_asks() {
    // The strict lexer refuses time as a command name. It can still
    // occur inside another wrapper.
    for wrapper in [
        "timeout 10",
        "command time",
        "nice -n 5",
        "nohup",
        "stdbuf -o L",
        "command",
        "builtin",
        "noglob",
        "xargs",
    ] {
        let (_dir, mut p) = policy();
        let tool = wrapper.split_whitespace().next().unwrap();
        let origin = RuleOrigin {
            scope: Scope::User,
            base_dir: p.project_root.clone(),
        };
        p.ask
            .push(parse_rule(&format!("Bash({tool} *)"), origin).unwrap());
        let wrapped = format!("{wrapper} make lint");
        let line = format!("{wrapped} && touch marker");
        let trial = PolicyOverlay::new();
        let rules = trial.add_exact(&line, GrantScope::Session).unwrap();
        assert_eq!(rules[0].spec.as_deref(), Some("make lint"), "{wrapper}");
        let after = trial.apply(&p, None);
        assert_eq!(repeat(&after, "make lint"), Decision::Allow);
        assert!(matches!(repeat(&after, &wrapped), Decision::Ask { .. }));
        assert_eq!(
            command(&p, &line).coverage,
            ApprovalCoverage::Stripped,
            "{line}"
        );
    }
}

#[test]
fn an_unnamed_grant_also_checks_later_wrappers_that_still_ask() {
    let (_dir, mut p) = policy();
    assert_eq!(
        command(&p, "timeout 10 make lint && touch marker").coverage,
        ApprovalCoverage::Partial {
            covered: vec!["make lint".into(), "touch".into()],
            still_ask: vec![],
        }
    );
    let origin = RuleOrigin {
        scope: Scope::User,
        base_dir: p.project_root.clone(),
    };
    p.ask.push(parse_rule("Bash(timeout *)", origin).unwrap());
    for line in [
        "git fetch https://example.invalid/repo && touch marker && timeout 10 make lint".into(),
        "touch marker; timeout 10 make lint".into(),
        format!(
            "{} && timeout 10 make lint",
            ["touch marker"; 32].join(" && ")
        ),
    ] {
        assert_eq!(
            command(&p, &line).coverage,
            ApprovalCoverage::Stripped,
            "{line}"
        );
    }
}

#[test]
fn a_trial_must_stop_at_least_one_parts_question() {
    let (_dir, p) = policy();
    let fetch = "git fetch https://example.invalid/repo";
    for count in [2, 33, 256] {
        let line = vec![fetch; count].join(" && ");
        assert_eq!(
            command(&p, &line).coverage,
            ApprovalCoverage::None,
            "{count}"
        );
        let useful = format!("{line} && touch marker");
        if count < 256 {
            assert_eq!(command(&p, &useful).coverage, ApprovalCoverage::Unnamed);
        }
    }
}

#[test]
fn a_push_behind_a_wrapper_or_an_absolute_path_keeps_the_git_name() {
    let (_dir, p) = policy();
    for git in ["env git", "/usr/bin/git"] {
        let q = command(&p, &format!("{git} push origin main && make lint"));
        assert_eq!(q.name, "git push");
        assert_eq!(
            q.explanation(""),
            "git push always asks first. It can change a remote."
        );
        assert_eq!(
            q.coverage,
            ApprovalCoverage::Partial {
                covered: vec!["make".into()],
                still_ask: vec!["git push".into()],
            }
        );
    }
}
