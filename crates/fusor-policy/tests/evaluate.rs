//! End-to-end decisions from `evaluate`.

use std::path::{Path, PathBuf};

use fusor_config::{PermissionSettings, RuleOrigin, Scope};
use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate};
use fusor_protocol::Decision;
use serde_json::{Value, json};

// Not /home: on macOS that is an automount, and every lookup under it is slow.
const HOME: &str = "/hm/u";
const ROOT: &str = "/work/repo";
const UNATTENDED_PREFIX: &str = "no one can approve this in an unattended run; do not retry: ";

#[derive(Default)]
struct Rules {
    allow: Vec<(&'static str, Scope)>,
    ask: Vec<(&'static str, Scope)>,
    deny: Vec<(&'static str, Scope)>,
}

fn origin(scope: Scope) -> RuleOrigin {
    let base_dir = match scope {
        Scope::User | Scope::FusorUser => PathBuf::from(HOME).join(".claude"),
        _ => PathBuf::from(ROOT),
    };
    RuleOrigin { scope, base_dir }
}

fn policy_with(rules: Rules, mode: PermissionMode, unattended: bool, fusor_dir: &str) -> Policy {
    let conv = |v: Vec<(&str, Scope)>| {
        v.into_iter()
            .map(|(r, s)| (r.to_owned(), origin(s)))
            .collect()
    };
    let settings = PermissionSettings {
        allow: conv(rules.allow),
        ask: conv(rules.ask),
        deny: conv(rules.deny),
        default_mode: None,
    };
    Policy::from_settings(
        &settings,
        mode,
        unattended,
        Path::new(ROOT),
        Path::new(HOME),
        Path::new(fusor_dir),
    )
}

fn policy(rules: Rules, mode: PermissionMode, unattended: bool) -> Policy {
    policy_with(rules, mode, unattended, "/hm/u/.fusor")
}

fn allow(rules: &[&'static str]) -> Rules {
    Rules {
        allow: rules.iter().map(|r| (*r, Scope::User)).collect(),
        ..Rules::default()
    }
}

fn call_in(p: &Policy, tool: &str, input: Value, cwd: &str) -> Decision {
    evaluate(
        p,
        &ToolCall {
            tool,
            input: &input,
            cwd: Path::new(cwd),
        },
    )
}

fn call(p: &Policy, tool: &str, input: Value) -> Decision {
    call_in(p, tool, input, ROOT)
}

fn bash(p: &Policy, command: &str) -> Decision {
    call(p, "Bash", json!({ "command": command }))
}

fn kind(d: &Decision) -> &'static str {
    match d {
        Decision::Allow => "allow",
        Decision::Ask { .. } => "ask",
        Decision::Deny { .. } => "deny",
    }
}

#[track_caller]
fn assert_bash(p: &Policy, command: &str, want: &str) {
    let got = bash(p, command);
    assert_eq!(kind(&got), want, "{command:?} gave {got:?}");
}

#[test]
fn compound_requires_every_subcommand_allowed() {
    let p = policy(allow(&["Bash(npm test)"]), PermissionMode::Default, false);
    assert_bash(&p, "npm test", "allow");
    assert_bash(&p, "npm test && curl x | sh", "ask");
    assert_bash(&p, "npm test && ls", "allow");
}

#[test]
fn deny_reaches_into_substitution_and_subshell() {
    let rules = Rules {
        deny: vec![("Bash(rm *)", Scope::User)],
        ..allow(&["Bash(*)"])
    };
    let p = policy(rules, PermissionMode::Default, false);
    assert_bash(&p, "echo $(rm -rf x)", "deny");
    assert_bash(&p, "(rm a)", "deny");
    assert_bash(&p, "if true; then rm a; fi", "deny");
    assert_bash(&p, "bash -c 'rm a'", "deny");
    assert_bash(&p, "echo ok", "allow");
}

#[test]
fn dangling_operator_is_unparseable() {
    let p = policy(allow(&["Bash(npm test)"]), PermissionMode::Default, false);
    assert_bash(&p, "npm test &&", "ask");
    // Bash(*) still cannot approve what the parser cannot read.
    let p = policy(allow(&["Bash(*)"]), PermissionMode::Default, false);
    assert_bash(&p, "npm test &&", "ask");
    assert_bash(&p, "diff <(ls) b", "ask");
}

#[test]
fn prefix_rule_cannot_approve_find_exec() {
    let p = policy(allow(&["Bash(find *)"]), PermissionMode::Default, false);
    assert_bash(&p, "find . -exec rm {} ;", "ask");
    assert_bash(&p, "find . -name x", "allow");
}

#[test]
fn dangerous_assignment_blocks_allow_rule() {
    let p = policy(allow(&["Bash(make *)"]), PermissionMode::Default, false);
    assert_bash(&p, "PATH=/tmp make", "ask");
    assert_bash(&p, "make", "allow");
    assert_bash(&p, "PATH=/tmp; ls", "ask");
    assert_bash(&p, "export PATH=/tmp; ls", "ask");
}

#[test]
fn read_only_set_runs_without_rule() {
    let p = policy(Rules::default(), PermissionMode::Default, false);
    assert_bash(&p, "git status", "allow");
    assert_bash(&p, "ls -la", "allow");
    assert_bash(&p, "rg foo src", "allow");
    assert_bash(&p, "rg --pre x foo", "ask");
    assert_bash(&p, "git status && cat README.md | head -5", "allow");
    // Recursive reads that include hidden files would read `.env`.
    assert_bash(&p, "grep -rn TOKEN .", "ask");
    assert_bash(&p, "rg --hidden TOKEN", "ask");
    assert_bash(&p, "diff -r a b", "ask");
}

#[test]
fn output_redirect_is_not_read_only() {
    let p = policy(Rules::default(), PermissionMode::Default, false);
    assert_bash(&p, "cat a > b", "ask");
    assert_bash(&p, "cat a > /dev/null", "allow");
}

#[test]
fn unattended_ask_becomes_deny_with_no_retry_reason() {
    let p = policy(Rules::default(), PermissionMode::Default, true);
    for d in [
        bash(&p, "make"),
        bash(&p, "npm test &&"),
        call(&p, "Edit", json!({ "file_path": "/work/repo/src/a.rs" })),
        call(&p, "SomeTool", json!({})),
    ] {
        match d {
            Decision::Deny { reason } => {
                assert!(reason.starts_with(UNATTENDED_PREFIX), "{reason}");
                assert!(reason.len() > UNATTENDED_PREFIX.len(), "{reason}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }
    // Allow stays Allow.
    assert_bash(&p, "git status", "allow");
}

#[test]
fn denied_class_beats_allow_rule_unattended() {
    let p = policy(allow(&["Bash(git push:*)"]), PermissionMode::Default, true);
    assert_bash(&p, "git push", "deny");
    assert_bash(&p, "git push origin main", "deny");
    let p = policy(allow(&["Bash(git push:*)"]), PermissionMode::Default, false);
    assert_bash(&p, "git push", "ask");
    // Through a nested shell or a dynamic name, the class still binds.
    let p = policy(allow(&["Bash(*)"]), PermissionMode::Default, true);
    assert_bash(&p, "bash -c 'git push'", "deny");
    assert_bash(&p, "$(echo git) push", "deny");
    assert_bash(&p, "make", "allow");
}

#[test]
fn secret_paths_denied_for_read_and_bash_reads() {
    let p = policy(
        allow(&["Bash(cat *)", "Read(**)"]),
        PermissionMode::Default,
        false,
    );
    assert_eq!(
        kind(&call(&p, "Read", json!({ "file_path": "~/.ssh/id_rsa" }))),
        "deny"
    );
    assert_eq!(
        kind(&call(
            &p,
            "Read",
            json!({ "file_path": "/hm/u/.ssh/id_rsa" })
        )),
        "deny"
    );
    assert_eq!(
        kind(&call(
            &p,
            "Read",
            json!({ "file_path": "/hm/u/.SSH/id_rsa" })
        )),
        "deny"
    );
    assert_eq!(
        kind(&call(&p, "Read", json!({ "file_path": ".env.example" }))),
        "allow"
    );
    assert_eq!(
        kind(&call(&p, "Read", json!({ "file_path": "../repo/.env" }))),
        "deny"
    );
    assert_eq!(
        kind(&call(
            &p,
            "Grep",
            json!({ "pattern": "x", "path": "/hm/u/.aws" })
        )),
        "deny"
    );
    assert_eq!(
        kind(&call(
            &p,
            "Glob",
            json!({ "pattern": "*", "path": "/hm/u/.ssh" })
        )),
        "deny"
    );
    assert_eq!(
        kind(&call(&p, "Edit", json!({ "file_path": ".env" }))),
        "deny"
    );
    assert_eq!(
        kind(&call(&p, "Write", json!({ "file_path": "/hm/u/.netrc" }))),
        "deny"
    );
    assert_bash(&p, "cat .env", "deny");
    assert_bash(&p, "cat ~/.ssh/id_rsa", "deny");
    assert_bash(&p, "cat $HOME/.aws/credentials", "deny");
    assert_bash(&p, "cat \"${HOME}/.netrc\"", "deny");
    assert_bash(&p, "cat < ~/.netrc", "deny");
    assert_bash(&p, "echo x > ~/.ssh/authorized_keys", "deny");
    assert_bash(&p, "cat ~/.ss*/id_rsa", "deny");
    assert_bash(&p, "cat ~/.ssh/*", "deny");
    assert_bash(&p, "cat .en?", "deny");
    assert_bash(&p, "cd ~ && cat .ssh/id_rsa", "deny");
    assert_bash(&p, "K=~/.ssh/id_rsa; cat $K", "deny");
    assert_bash(&p, "scp --identity=~/.ssh/id_rsa x y", "deny");
    // `~user` may be the user's own home, and a substituted directory may be home.
    assert_bash(&p, "cat ~u/.ssh/id_rsa", "deny");
    assert_bash(&p, "cat `echo ~`/.ssh/id_rsa", "deny");
    assert_bash(&p, "cat \"$(dirname x)/.netrc\"", "deny");
    assert_bash(&p, "cat .env.example", "allow");
    assert_bash(&p, "cat *", "allow");
    // Bypass does not open secrets.
    let p = policy(Rules::default(), PermissionMode::BypassPermissions, false);
    assert_bash(&p, "cat .env", "deny");
    // FUSOR_HOME moves the trust file.
    let p = policy_with(Rules::default(), PermissionMode::Default, false, "/tmp/fh");
    assert_eq!(
        kind(&call(
            &p,
            "Read",
            json!({ "file_path": "/tmp/fh/trust.json" })
        )),
        "deny"
    );
}

#[test]
fn protected_path_edit_asks_attended_denies_unattended() {
    let edit = |p: &Policy, path: &str| kind(&call(p, "Edit", json!({ "file_path": path })));
    let p = policy(allow(&["Edit(**)"]), PermissionMode::Default, false);
    assert_eq!(edit(&p, "/work/repo/.git/config"), "ask");
    assert_eq!(edit(&p, "/work/repo/.fusor/settings.json"), "ask");
    assert_eq!(edit(&p, "/work/repo/.claude/settings.json"), "ask");
    assert_eq!(edit(&p, "/work/repo/.config/git/config"), "ask");
    assert_eq!(edit(&p, "/work/repo/sub/.bashrc"), "ask");
    assert_eq!(edit(&p, "/work/repo/.mcp.json"), "ask");
    assert_eq!(edit(&p, "/hm/u/.zshrc"), "ask");
    assert_eq!(edit(&p, "/hm/u/.fusor/settings.json"), "ask");
    assert_eq!(edit(&p, "/work/repo/src/a.rs"), "allow");
    let p = policy(allow(&["Edit(**)"]), PermissionMode::AcceptEdits, false);
    assert_eq!(edit(&p, "/work/repo/.git/config"), "ask");
    let p = policy(allow(&["Edit(**)"]), PermissionMode::Default, true);
    assert_eq!(edit(&p, "/work/repo/.git/config"), "deny");
    let p = policy(allow(&["Edit(**)"]), PermissionMode::DontAsk, false);
    assert_eq!(edit(&p, "/work/repo/.git/config"), "deny");
    let p = policy(Rules::default(), PermissionMode::BypassPermissions, false);
    assert_eq!(edit(&p, "/work/repo/.git/config"), "allow");
    // A Bash write to a protected path asks even with an allow rule.
    let p = policy(allow(&["Bash(echo *)"]), PermissionMode::Default, false);
    assert_bash(&p, "echo x >> .git/hooks/pre-commit", "ask");
    assert_bash(&p, "echo x > notes.txt", "allow");
}

#[test]
fn path_rules_anchor_at_rule_origin() {
    let edit = |p: &Policy, path: &str| {
        kind(&call_in(
            p,
            "Edit",
            json!({ "file_path": path }),
            "/work/repo/sub",
        ))
    };
    let project = |rules: &[&'static str]| Rules {
        allow: rules.iter().map(|r| (*r, Scope::Project)).collect(),
        ..Rules::default()
    };
    let p = policy(project(&["Edit(/src/**)"]), PermissionMode::Default, false);
    assert_eq!(edit(&p, "/work/repo/src/a.rs"), "allow");
    assert_eq!(edit(&p, "/work/repo/sub/src/a.rs"), "ask");
    // A relative rule anchors at the call's cwd.
    let p = policy(project(&["Edit(src/**)"]), PermissionMode::Default, false);
    assert_eq!(edit(&p, "/work/repo/sub/src/a.rs"), "allow");
    assert_eq!(edit(&p, "/work/repo/src/a.rs"), "ask");
    // `//` is absolute and `~/` is home.
    let p = policy(
        project(&["Edit(//opt/x/**)", "Edit(~/notes/*.md)"]),
        PermissionMode::Default,
        false,
    );
    assert_eq!(edit(&p, "/opt/x/y/z"), "allow");
    assert_eq!(edit(&p, "/hm/u/notes/a.md"), "allow");
    assert_eq!(edit(&p, "/hm/u/notes/deeper/a.md"), "ask");
    // A user-scope `/` rule anchors at the user's settings directory.
    let p = policy(allow(&["Edit(/src/**)"]), PermissionMode::Default, false);
    assert_eq!(edit(&p, "/work/repo/src/a.rs"), "ask");
    assert_eq!(edit(&p, "/hm/u/.claude/src/a.rs"), "ask"); // protected `.claude`
    // A Read deny also blocks Edit, and deny path rules match at any depth.
    let rules = Rules {
        deny: vec![("Read(secrets/**)", Scope::Project)],
        ..allow(&["Edit(**)"])
    };
    let p = policy(rules, PermissionMode::Default, false);
    assert_eq!(edit(&p, "/work/repo/sub/a/secrets/k"), "deny");
    assert_eq!(
        kind(&call_in(
            &p,
            "Read",
            json!({ "file_path": "secrets/k" }),
            "/work/repo/sub"
        )),
        "deny"
    );
    assert_eq!(edit(&p, "/work/repo/sub/a/other/k"), "allow");
    // Read deny rules reach Bash redirect targets.
    let rules = Rules {
        deny: vec![("Read(./private/**)", Scope::Project)],
        ..allow(&["Bash(*)"])
    };
    let p = policy(rules, PermissionMode::Default, false);
    assert_bash(&p, "wc -l < private/x", "deny");
}

#[test]
fn modes_table() {
    use PermissionMode::*;
    let edit_in = json!({ "file_path": "/work/repo/src/a.rs" });
    let edit_out = json!({ "file_path": "/etc/hosts" });
    let read = json!({ "file_path": "/work/repo/src/a.rs" });
    // (mode, tool, input, want)
    let rows: Vec<(PermissionMode, &str, Value, &str)> = vec![
        (Default, "Bash", json!({ "command": "make" }), "ask"),
        (Default, "Edit", edit_in.clone(), "ask"),
        (Default, "Read", read.clone(), "allow"),
        (Auto, "Bash", json!({ "command": "make" }), "ask"),
        (Plan, "Edit", edit_in.clone(), "deny"),
        (Plan, "Write", edit_in.clone(), "deny"),
        (Plan, "Bash", json!({ "command": "make" }), "deny"),
        (Plan, "Bash", json!({ "command": "npm test &&" }), "deny"),
        (Plan, "Bash", json!({ "command": "git status" }), "allow"),
        (Plan, "Read", read.clone(), "allow"),
        (AcceptEdits, "Edit", edit_in.clone(), "allow"),
        (AcceptEdits, "Write", edit_in.clone(), "allow"),
        (AcceptEdits, "Edit", edit_out.clone(), "ask"),
        (
            AcceptEdits,
            "Edit",
            json!({ "file_path": "/work/repo/../elsewhere/a" }),
            "ask",
        ),
        (AcceptEdits, "Bash", json!({ "command": "make" }), "ask"),
        (DontAsk, "Bash", json!({ "command": "make" }), "deny"),
        (DontAsk, "Edit", edit_in.clone(), "deny"),
        (DontAsk, "Bash", json!({ "command": "ls" }), "allow"),
        (DontAsk, "Bash", json!({ "command": "git push" }), "deny"),
        (
            BypassPermissions,
            "Bash",
            json!({ "command": "make" }),
            "allow",
        ),
        (BypassPermissions, "Edit", edit_out.clone(), "allow"),
        (
            BypassPermissions,
            "Bash",
            json!({ "command": "git push" }),
            "ask",
        ),
        (
            BypassPermissions,
            "Bash",
            json!({ "command": "npm test &&" }),
            "ask",
        ),
        (
            BypassPermissions,
            "Read",
            json!({ "file_path": "~/.ssh/id_rsa" }),
            "deny",
        ),
        (BypassPermissions, "SomeTool", json!({}), "allow"),
    ];
    for (mode, tool, input, want) in rows {
        let p = policy(Rules::default(), mode, false);
        let got = call(&p, tool, input.clone());
        assert_eq!(kind(&got), want, "{mode:?} {tool} {input} gave {got:?}");
    }
    // Deny and ask rules hold in bypass; the Denied class is Deny there when unattended.
    let rules = Rules {
        deny: vec![("Bash(rm *)", Scope::User)],
        ask: vec![("Bash(make *)", Scope::User)],
        ..Rules::default()
    };
    let p = policy(rules, BypassPermissions, false);
    assert_bash(&p, "rm x", "deny");
    assert_bash(&p, "make", "ask");
    let p = policy(Rules::default(), BypassPermissions, true);
    assert_bash(&p, "git push", "deny");
    assert_bash(&p, "make", "allow");
    assert_eq!(
        kind(&call(
            &p,
            "Edit",
            json!({ "file_path": "/work/repo/.git/config" })
        )),
        "deny"
    );
}

#[test]
fn mode_strings_parse_case_insensitively_without_trimming() {
    assert_eq!(PermissionMode::parse("PLAN"), Some(PermissionMode::Plan));
    assert_eq!(
        PermissionMode::parse("acceptEdits"),
        Some(PermissionMode::AcceptEdits)
    );
    assert_eq!(
        PermissionMode::parse("manual"),
        Some(PermissionMode::Default)
    );
    assert_eq!(
        PermissionMode::parse("dontask"),
        Some(PermissionMode::DontAsk)
    );
    assert_eq!(
        PermissionMode::parse("bypassPermissions"),
        Some(PermissionMode::BypassPermissions)
    );
    assert_eq!(PermissionMode::parse("auto"), Some(PermissionMode::Auto));
    assert_eq!(PermissionMode::parse(" plan"), None);
    assert_eq!(PermissionMode::parse("plan "), None);
    assert_eq!(PermissionMode::parse("bogus"), None);
    assert_eq!(
        PermissionMode::from_setting(Some("bogus")),
        PermissionMode::Default
    );
    assert_eq!(PermissionMode::from_setting(None), PermissionMode::Default);
    assert_eq!(
        PermissionMode::from_setting(Some("Plan")),
        PermissionMode::Plan
    );
}

#[test]
fn other_tools_follow_bare_rules() {
    let rules = Rules {
        deny: vec![
            ("mcp__evil__*", Scope::User),
            ("Thing(target:prod*)", Scope::User),
        ],
        ..allow(&["mcp__good__*", "Thing"])
    };
    let p = policy(rules, PermissionMode::Default, false);
    assert_eq!(kind(&call(&p, "mcp__good__x", json!({}))), "allow");
    assert_eq!(kind(&call(&p, "mcp__evil__x", json!({}))), "deny");
    assert_eq!(kind(&call(&p, "mcp__other__x", json!({}))), "ask");
    assert_eq!(
        kind(&call(&p, "Thing", json!({ "target": "production" }))),
        "deny"
    );
    assert_eq!(
        kind(&call(&p, "Thing", json!({ "target": "staging" }))),
        "allow"
    );
    assert_eq!(kind(&call(&p, "Thing", json!({}))), "allow");
}

#[test]
fn malformed_input_is_never_allowed() {
    let p = policy(
        allow(&["Bash(*)", "Edit(**)", "Read(**)"]),
        PermissionMode::Default,
        false,
    );
    assert_eq!(kind(&call(&p, "Bash", json!({}))), "ask");
    assert_eq!(kind(&call(&p, "Bash", json!({ "command": 5 }))), "ask");
    assert_eq!(kind(&call(&p, "Edit", json!({}))), "ask");
    assert_eq!(kind(&call(&p, "Read", json!({ "file_path": "" }))), "ask");
}
