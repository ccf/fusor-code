//! The offline report explains the same trusted skill headers as launch.

mod common;

use common::{Env, TEST_KEY};
use serde_json::{Value, json};
use std::fs;

fn report(env: &Env, json: bool) -> String {
    let mut cmd = env.fusor();
    cmd.arg("config");
    if json {
        cmd.arg("--json");
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn config_shows_selected_headers_and_redacted_metadata_without_running_or_loading_bodies() {
    let env = Env::new();
    let repo = env.repo_path();
    for (name, body) in [
        (
            "release",
            format!(
                "---\ndescription: Draft notes.\nlicense: MIT\ncompatibility: offline\nmetadata: {{author: {TEST_KEY}}}\n---\n!`touch marker`\nprivate body"
            ),
        ),
        ("hidden", "disabled text".into()),
        ("broken", "---\npaths: false\n---\nprivate body".into()),
        ("ignored", "ignored text".into()),
        ("denied", "denied text".into()),
        (
            "manual",
            "---\ndisable-model-invocation: true\nallowed-tools: Read, Bash(git *), WebFetch, mcp__x\n---\nManual."
                .into(),
        ),
    ] {
        let folder = repo.join(".claude/skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), body).unwrap();
    }
    fs::write(repo.join(".fusorignore"), ".claude/skills/ignored/\n").unwrap();
    env.write_claude_settings(json!({"permissions":{"deny":["Read(**/denied/SKILL.md)"]}}));
    env.write_fusor_settings(
        json!({"skills":{"hidden":{"enabled":false}},"extensions":{"skillShell":false}}),
    );
    for json in [false, true] {
        let text = report(&env, json);
        assert!(
            !text.contains("Draft notes") && !text.contains("broken/SKILL.md"),
            "{text}"
        );
    }
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    let json = report(&env, true);
    let text = report(&env, false);
    for output in [&text, &json] {
        for hidden in [
            TEST_KEY,
            "private body",
            "touch marker",
            "disabled text",
            "denied text",
            "ignored text",
        ] {
            assert!(!output.contains(hidden), "{output}");
        }
        for shown in [
            "Draft notes.",
            "MIT",
            "offline",
            "redacted",
            "broken/SKILL.md",
            "extensions.skillShell",
        ] {
            assert!(output.contains(shown), "{shown} missing from {output}");
        }
    }
    assert!(text.contains("skills.hidden.enabled"), "{text}");
    for output in [&text, &json] {
        let ignored = "ignored in allowed-tools: WebFetch, mcp__x";
        assert!(output.contains(ignored), "{output}");
    }
    assert!(!text.contains("Nothing was skipped."));
    let doc: Value = serde_json::from_str(&json).unwrap();
    let skills = doc["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 2, "{doc:#}");
    assert_eq!(skills[0]["name"], "manual");
    assert_eq!(skills[0]["model_invocable"], false);
    assert_eq!(
        skills[1]["source"],
        json!(repo.join(".claude/skills/release/SKILL.md"))
    );
    assert_eq!(skills[1]["license"], "MIT");
    assert_eq!(doc["effective"]["extensions.skillShell"]["value"], false);
    assert_eq!(doc["skill_switches"][0]["enabled"], false);
    assert!(!repo.join("marker").exists());
    assert!(env.requests().is_empty());
}

#[test]
fn config_lists_commands_beside_skills() {
    let env = Env::new();
    let folder = env.home.path().join(".claude/commands/review");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("links.md"), "Check links.\nprivate body").unwrap();
    fs::write(folder.join("../help.md"), "Mine.").unwrap();
    let doc: Value = serde_json::from_str(&report(&env, true)).unwrap();
    assert_eq!(doc["skills"].as_array().unwrap().len(), 1, "{doc:#}");
    assert_eq!(doc["skills"][0]["kind"], "command");
    assert_eq!(doc["skills"][0]["name"], "review:links");
    let text = report(&env, false);
    assert!(
        text.contains("Command review:links  Check links."),
        "{text}"
    );
    assert!(text.contains("/help is a built-in command"), "{text}");
    assert!(!text.contains("private body"));
}

#[test]
fn config_reads_personal_headers_but_no_project_extensions_before_trust() {
    let env = Env::new();
    let folder = env.home.path().join(".claude/skills/review");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("SKILL.md"), "Personal.\nMore.").unwrap();
    let folder = env.repo_path().join(".fusor/skills/review");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("SKILL.md"), "Project.").unwrap();
    let untrusted = report(&env, true);
    assert!(untrusted.contains("Personal."));
    assert!(!untrusted.contains(".fusor/skills/review"));
    assert!(env.fusor().arg("trust").output().unwrap().status.success());
    let trusted = report(&env, true);
    assert!(
        trusted.contains("Personal.") && trusted.contains("shadowed by"),
        "{trusted}"
    );
    assert!(trusted.contains(".fusor/skills/review"));
    assert!(!trusted.contains("Project."));
    assert!(env.requests().is_empty());
}
