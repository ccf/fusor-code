//! Permission rule parsing and matching.

use std::path::PathBuf;

use fusor_config::{RuleOrigin, Scope};
use fusor_policy::{RuleKind, parse_rule, split_commands};

fn origin() -> RuleOrigin {
    RuleOrigin {
        scope: Scope::User,
        base_dir: PathBuf::from("/home/u/.claude"),
    }
}

fn bash_matches(rule: &str, command: &str, kind: RuleKind) -> bool {
    let rule = parse_rule(rule, origin()).unwrap();
    // The first command is the one written; `find -exec` adds the command it runs.
    let cmds = split_commands(command).unwrap();
    rule.matches_command(&cmds[0], kind)
}

#[test]
fn rule_matching_table() {
    let rows = [
        ("Bash(npm run test:*)", "npm run test unit", true),
        ("Bash(npm run test:*)", "npm run test", true),
        ("Bash(npm run test:*)", "npm run test:unit", false),
        ("Bash(ls *)", "ls", true),
        ("Bash(ls *)", "lsof", false),
        ("Bash(ls*)", "lsof", true),
        ("Bash(*)", "anything", true),
        ("Bash(git diff *)", "timeout 5 git diff HEAD", true),
        // Extra rows.
        ("Bash", "anything at all", true),
        ("Bash(npm test)", "npm test", true),
        ("Bash(npm test)", "npm test --watch", false),
        ("Bash(git * main)", "git checkout main", true),
        ("Bash(git * main)", "git checkout dev", false),
        ("Bash(echo *)", "nohup echo hi", true),
        // `xargs` feeds arguments from stdin, so nothing approves it (round 2 ruling).
        ("Bash(echo *)", "xargs echo", false),
        ("Bash(echo *)", "xargs -n1 echo", false),
        ("Bash(a:*b)", "a:xb", true),
    ];
    for (rule, command, expected) in rows {
        assert_eq!(
            bash_matches(rule, command, RuleKind::Allow),
            expected,
            "{rule} vs {command:?}"
        );
    }
}

#[test]
fn deny_rules_see_past_assignments_and_env() {
    assert!(bash_matches("Bash(rm *)", "FOO=1 rm -rf x", RuleKind::Deny));
    assert!(bash_matches(
        "Bash(rm *)",
        "env FOO=1 rm -rf x",
        RuleKind::Deny
    ));
    assert!(bash_matches(
        "Bash(rm *)",
        "sudo -u root rm x",
        RuleKind::Deny
    ));
    assert!(bash_matches("Bash(rm *)", "/bin/rm x", RuleKind::Deny));
    // An allow rule does not see past `env` or a full path.
    assert!(!bash_matches(
        "Bash(rm *)",
        "env FOO=1 rm -rf x",
        RuleKind::Allow
    ));
    assert!(!bash_matches("Bash(rm *)", "/bin/rm x", RuleKind::Allow));
}

#[test]
fn parse_rule_forms() {
    let r = parse_rule("Bash", origin()).unwrap();
    assert_eq!((r.tool.as_str(), r.spec.as_deref()), ("Bash", None));
    let r = parse_rule("Bash(*)", origin()).unwrap();
    assert_eq!(r.spec, None, "Bash(*) equals Bash");
    let r = parse_rule("Bash(echo (a))", origin()).unwrap();
    assert_eq!(
        r.spec.as_deref(),
        Some("echo (a)"),
        "parens in a specifier are literal"
    );
    let r = parse_rule("Read(//etc/**)", origin()).unwrap();
    assert_eq!(
        (r.tool.as_str(), r.spec.as_deref()),
        ("Read", Some("//etc/**"))
    );
    assert_eq!(r.origin, origin());
    for bad in ["", "Bash(", "Bash()", "Bash(x", "(x)", "Ba sh", "Bash(x)y"] {
        assert!(
            parse_rule(bad, origin()).is_err(),
            "{bad:?} should not parse"
        );
    }
}

#[test]
fn prefix_rules_cannot_approve_dangerous_forms() {
    let rows = [
        ("Bash(find *)", "find . -exec rm {} ;"),
        ("Bash(find *)", "find . -execdir rm {} +"),
        ("Bash(find *)", "find . -ok rm {} ;"),
        ("Bash(find *)", "find . -delete"),
        ("Bash(find *)", "find . -fprint out"),
        ("Bash(find *)", "find . -fprintf out %p"),
        ("Bash(rg *)", "rg --pre x foo"),
        ("Bash(rg *)", "rg --pre=x foo"),
        ("Bash(fd *)", "fd -x rm"),
        ("Bash(fd *)", "fd -HX rm"),
        ("Bash(watch *)", "watch ls"),
        ("Bash(setsid *)", "setsid ls"),
        ("Bash(ionice *)", "ionice ls"),
        ("Bash(flock *)", "flock f ls"),
        ("Bash(*)", "watch ls"),
    ];
    for (rule, command) in rows {
        assert!(
            !bash_matches(rule, command, RuleKind::Allow),
            "{rule} approved {command:?}"
        );
    }
    // An exact rule is not a prefix rule.
    assert!(bash_matches(
        "Bash(find . -delete)",
        "find . -delete",
        RuleKind::Allow
    ));
    // Deny rules still match them.
    assert!(bash_matches(
        "Bash(find *)",
        "find . -delete",
        RuleKind::Deny
    ));
}

#[test]
fn dangerous_assignments_block_allow_but_not_deny() {
    for cmd in [
        "PATH=/tmp make",
        "LD_PRELOAD=x make",
        "DYLD_INSERT_LIBRARIES=x make",
        "BASH_ENV=x make",
        "ENV=x make",
        "PROMPT_COMMAND=x make",
        "IFS=x make",
        "GIT_SSH_COMMAND=x make",
    ] {
        assert!(!bash_matches("Bash(make *)", cmd, RuleKind::Allow), "{cmd}");
        assert!(bash_matches("Bash(make *)", cmd, RuleKind::Deny), "{cmd}");
    }
    // Round 4: only locale and display settings keep an allow rule's approval.
    assert!(!bash_matches(
        "Bash(make *)",
        "CC=clang make",
        RuleKind::Allow
    ));
    assert!(bash_matches(
        "Bash(make *)",
        "LC_ALL=C TERM=dumb make",
        RuleKind::Allow
    ));
}
