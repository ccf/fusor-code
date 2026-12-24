//! The offline report lists the roles that subagent files give, and what became of the rest.

mod common;

use common::{Env, TEST_KEY};
use serde_json::{Value, json};
use std::fs;

fn report(env: &Env, args: &[&str]) -> String {
    let out = env.fusor().arg("config").args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn config_lists_roles_and_why_some_are_skipped() {
    let env = Env::new();
    let repo = env.repo_path();
    let personal = env.home.path().join(".claude/agents");
    let project = repo.join(".claude/agents");
    fs::create_dir_all(&personal).unwrap();
    fs::create_dir_all(project.join("docs")).unwrap();
    let links = format!(
        "---\nname: check-links\ndescription: Checks links with {TEST_KEY}.\n\
         tools: Read, Grep, WebFetch\npermissionMode: plan\nmodel: haiku\neffort: low\n\
         maxTurns: 9\nskills: release\nisolation: worktree\ncolor: red\n---\nprivate body"
    );
    fs::write(project.join("docs/links.md"), links).unwrap();
    let role = |name: &str, extra: &str| {
        format!("---\nname: {name}\ndescription: Is {name}.\n{extra}---\nprivate body")
    };
    fs::write(project.join("git.md"), role("git", "tools: Bash(git *)\n")).unwrap();
    fs::write(project.join("denied.md"), role("denied", "")).unwrap();
    fs::write(project.join("ignored.md"), role("ignored", "")).unwrap();
    fs::write(personal.join("own.md"), role("check-links", "")).unwrap();
    fs::write(personal.join("off.md"), role("off", "")).unwrap();
    fs::write(personal.join("README.md"), "private body").unwrap();
    fs::write(repo.join(".fusorignore"), ".claude/agents/ignored.md\n").unwrap();
    env.write_claude_settings(json!({"permissions":{"deny":["Read(**/denied.md)"]}}));
    env.write_fusor_settings(json!({"agents":{"off":{"enabled":false}}}));

    let untrusted = report(&env, &["--json"]);
    assert!(untrusted.contains("Is check-links."), "{untrusted}");
    assert!(!untrusted.contains("docs/links.md"), "{untrusted}");

    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    let (json, text) = (report(&env, &["--json"]), report(&env, &[]));
    for output in [&json, &text] {
        for hidden in [
            TEST_KEY,
            "private body",
            "Is denied.",
            "Is ignored.",
            "Is off.",
        ] {
            assert!(!output.contains(hidden), "{hidden} in {output}");
        }
        for shown in [
            "a pattern in tools cannot be kept, list the whole tool",
            "role file read refused",
            "turned off in settings",
            "shadowed by",
            "no name in its header, taken as documentation",
            "ignored color",
            "ignored in the tool lists: WebFetch",
        ] {
            assert!(output.contains(shown), "{shown} missing from {output}");
        }
    }
    let doc: Value = serde_json::from_str(&json).unwrap();
    let roles = doc["roles"].as_array().unwrap();
    assert_eq!(roles.len(), 1, "{doc:#}");
    let role = &roles[0];
    assert_eq!(role["name"], "check-links");
    assert_eq!(role["source"], json!(project.join("docs/links.md")));
    assert_eq!(role["tools"], json!(["Read", "Grep"]));
    assert_eq!(role["disallowed_tools"], json!([]));
    assert_eq!(role["permission_mode"], "plan");
    assert_eq!(role["model"], "haiku");
    assert_eq!(role["effort"], "low");
    assert_eq!(role["max_turns"], 9);
    assert_eq!(role["skills"], json!(["release"]));
    assert_eq!(role["isolation"], "worktree");
    assert_eq!(doc["role_switches"][0]["name"], "off");
    assert_eq!(doc["role_switches"][0]["enabled"], false);
    assert!(doc["skills"].as_array().unwrap().is_empty());

    assert!(text.contains("agents.off.enabled  false"), "{text}");
    assert!(text.contains("Role check-links  Checks links"), "{text}");
    assert!(text.contains("  tools  Read, Grep\n"), "{text}");
    assert!(text.contains("  model  haiku\n"), "{text}");
    assert!(!text.contains("Nothing was skipped."), "{text}");
    assert!(env.requests().is_empty());
}
