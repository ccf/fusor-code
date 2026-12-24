use super::*;
use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{PermissionMode, parse_rule};
use tempfile::TempDir;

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
