//! The worker policy (Ruling 15), the policy overlay (Rulings 13 and 42), the harness tools
//! (Ruling 46), git in a task directory (Ruling 79) and the policy-file hashes.

use std::fs;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, PermissionSettings, RuleOrigin, Scope};
use fusor_policy::{
    GrantScope, LEAD_TOOLS, PermissionMode, Policy, PolicyOverlay, ToolCall, UNATTENDED_PREFIX,
    evaluate, hash_policy_files,
};
use fusor_protocol::Decision;
use fusor_protocol::task::{Capabilities, TaskId};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A home with `~/.fusor` and `~/.claude`, a user repo, and a tasks root holding this
/// worker's task `s1/t1` and a sibling `s1/t2`.
struct Env {
    _dir: TempDir,
    base: PathBuf,
    home: PathBuf,
    fusor: PathBuf,
    repo: PathBuf,
    tasks: PathBuf,
    task: PathBuf,
    work: PathBuf,
    sibling: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let fusor = home.join(".fusor");
        let repo = base.join("repo");
        let tasks = base.join("state/tasks");
        let task = tasks.join("s1/t1");
        let work = task.join("work");
        let sibling = tasks.join("s1/t2");
        for d in [
            fusor.clone(),
            home.join(".claude"),
            home.join(".cargo/registry/src"),
            home.join(".cache/pip"),
            home.join(".cache/other"),
            repo.join(".git"),
            work.join(".git"),
            work.join("src"),
            task.join("notes"),
            sibling.join("work"),
            base.join("elsewhere"),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            _dir: dir,
            base,
            home,
            fusor,
            repo,
            tasks,
            task,
            work,
            sibling,
        }
    }

    fn lead(&self, allow: &[&str], mode: PermissionMode, unattended: bool) -> Policy {
        self.lead_with(allow, &[], mode, unattended)
    }

    fn lead_with(
        &self,
        allow: &[&str],
        deny: &[&str],
        mode: PermissionMode,
        unattended: bool,
    ) -> Policy {
        let origin = RuleOrigin {
            scope: Scope::User,
            base_dir: self.home.join(".claude"),
        };
        let conv =
            |v: &[&str]| -> Vec<_> { v.iter().map(|r| (r.to_string(), origin.clone())).collect() };
        let settings = PermissionSettings {
            allow: conv(allow),
            deny: conv(deny),
            ..PermissionSettings::default()
        };
        let mut p = Policy::from_settings(
            &settings,
            mode,
            unattended,
            &self.repo,
            &self.home,
            &self.fusor,
        );
        p.tasks_dir = Some(self.tasks.clone());
        p
    }

    fn worker_from(&self, base: &Policy, caps: &Capabilities) -> Policy {
        Policy::for_worker(base, &self.task, &self.work, &self.tasks, &self.repo, caps)
    }

    fn worker(&self, mode: PermissionMode, unattended: bool) -> Policy {
        self.worker_from(&self.lead(&[], mode, unattended), &Capabilities::default())
    }
}

fn call(p: &Policy, tool: &str, input: Value, cwd: &Path) -> Decision {
    evaluate(
        p,
        &ToolCall {
            tool,
            input: &input,
            cwd,
        },
    )
}

fn write(p: &Policy, path: &Path, cwd: &Path) -> Decision {
    call(
        p,
        "Write",
        json!({ "file_path": path.to_str().unwrap(), "content": "x" }),
        cwd,
    )
}

fn edit(p: &Policy, path: &Path, cwd: &Path) -> Decision {
    call(
        p,
        "Edit",
        json!({ "file_path": path.to_str().unwrap(), "old_string": "a", "new_string": "b" }),
        cwd,
    )
}

fn read(p: &Policy, path: &Path, cwd: &Path) -> Decision {
    call(
        p,
        "Read",
        json!({ "file_path": path.to_str().unwrap() }),
        cwd,
    )
}

fn bash(p: &Policy, command: &str, cwd: &Path) -> Decision {
    call(p, "Bash", json!({ "command": command }), cwd)
}

#[track_caller]
fn assert_ask(d: &Decision) {
    assert!(matches!(d, Decision::Ask { .. }), "expected Ask, got {d:?}");
}

#[track_caller]
fn assert_deny(d: &Decision) {
    assert!(
        matches!(d, Decision::Deny { .. }),
        "expected Deny, got {d:?}"
    );
}

#[track_caller]
fn assert_deny_with(d: &Decision, needle: &str) {
    match d {
        Decision::Deny { reason } => assert!(reason.contains(needle), "{reason}"),
        other => panic!("expected Deny containing {needle:?}, got {other:?}"),
    }
}

#[track_caller]
fn assert_unattended_deny(d: &Decision) {
    match d {
        Decision::Deny { reason } => assert!(reason.starts_with(UNATTENDED_PREFIX), "{reason}"),
        other => panic!("expected an unattended Deny, got {other:?}"),
    }
}

#[test]
fn worker_can_edit_inside_own_work_dir_without_ask() {
    let e = Env::new();
    for unattended in [false, true] {
        for mode in [
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::DontAsk,
        ] {
            let p = e.worker(mode, unattended);
            let file = e.work.join("src/lib.rs");
            assert_eq!(write(&p, &file, &e.work), Decision::Allow, "{mode:?}");
            assert_eq!(edit(&p, &file, &e.work), Decision::Allow, "{mode:?}");
            // Relative to cwd, and a new file in a new directory.
            let d = call(
                &p,
                "Write",
                json!({ "file_path": "new/dir/a.rs", "content": "x" }),
                &e.work,
            );
            assert_eq!(d, Decision::Allow);
            // Reads anywhere in the task directory, notes included.
            assert_eq!(
                read(&p, &e.task.join("notes/log"), &e.work),
                Decision::Allow
            );
        }
    }
    // Plan mode still changes nothing.
    let plan = e.worker(PermissionMode::Plan, false);
    assert_deny(&write(&plan, &e.work.join("src/lib.rs"), &e.work));
    // Outside work/ but inside the task directory, a write is not the no-prompt edit.
    let p = e.worker(PermissionMode::Default, false);
    assert_ask(&write(&p, &e.task.join("notes/x"), &e.work));
}

#[test]
fn worker_bash_redirect_follows_m0_gate() {
    let e = Env::new();
    let attended = e.worker(PermissionMode::Default, false);
    assert_ask(&bash(&attended, "echo x > a", &e.work));
    let unattended = e.worker(PermissionMode::Default, true);
    assert_unattended_deny(&bash(&unattended, "echo x > a", &e.work));
    // A read-only command in work/ still runs.
    assert_eq!(bash(&unattended, "ls src", &e.work), Decision::Allow);
}

#[test]
fn worker_protected_name_in_work_dir_still_asks() {
    let e = Env::new();
    let attended = e.worker(PermissionMode::AcceptEdits, false);
    let unattended = e.worker(PermissionMode::AcceptEdits, true);
    for rel in [
        ".githooks/pre-commit",
        ".git/config",
        ".claude/settings.json",
        "CLAUDE.md",
    ] {
        let path = e.work.join(rel);
        if rel == "CLAUDE.md" {
            // Not protected by M0: an instruction file is an ordinary edit.
            assert_eq!(write(&attended, &path, &e.work), Decision::Allow);
            continue;
        }
        assert_ask(&write(&attended, &path, &e.work));
        assert_unattended_deny(&write(&unattended, &path, &e.work));
    }
}

#[test]
fn worker_cannot_write_fusor_dir_claude_user_repo_or_git() {
    let e = Env::new();
    // Bypass and attended: the strongest mode still cannot.
    for p in [
        e.worker(PermissionMode::BypassPermissions, false),
        e.worker(PermissionMode::AcceptEdits, false),
        e.worker(PermissionMode::Default, true),
    ] {
        for target in [
            e.fusor.join("settings.json"),
            e.fusor.join("repos/x/config"),
            e.home.join(".claude/settings.json"),
            e.repo.join("src/main.rs"),
            e.repo.join(".git/config"),
        ] {
            assert_deny_with(&write(&p, &target, &e.work), "a sidekick cannot write");
            let cmd = format!("echo x > {}", target.display());
            assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot write");
            let cmd = format!("cp src/a {}", target.display());
            assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot write");
        }
        // Through `..` from work/, and through a command that names the repo.
        let up = "../../../../../repo/src/main.rs";
        assert_eq!(
            normalize(&e.work.join(up)),
            e.repo.join("src/main.rs"),
            "the test's `..` path"
        );
        assert_deny_with(
            &call(
                &p,
                "Write",
                json!({ "file_path": up, "content": "x" }),
                &e.work,
            ),
            "a sidekick cannot write",
        );
        assert_deny_with(
            &bash(&p, &format!("echo x > {up}"), &e.work),
            "a sidekick cannot write",
        );
        assert_deny_with(
            &bash(&p, &format!("rm {}", e.repo.join("a").display()), &e.work),
            "a sidekick cannot write",
        );
        assert_deny_with(&bash(&p, "rm -rf x", &e.repo), "a sidekick cannot write");
    }
}

#[test]
fn worker_cannot_write_through_a_symlink_that_escapes() {
    let e = Env::new();
    std::os::unix::fs::symlink(&e.repo, e.work.join("repo-link")).unwrap();
    std::os::unix::fs::symlink(&e.sibling, e.work.join("sib-link")).unwrap();
    let p = e.worker(PermissionMode::AcceptEdits, false);
    for path in [
        e.work.join("repo-link/src/main.rs"),
        e.work.join("sib-link/work/a"),
    ] {
        assert_deny_with(&write(&p, &path, &e.work), "a sidekick cannot write");
        assert_deny_with(
            &bash(&p, &format!("echo x > {}", path.display()), &e.work),
            "a sidekick cannot write",
        );
    }
}

#[test]
fn worker_cannot_write_sibling_task_dir() {
    let e = Env::new();
    let p = e.worker(PermissionMode::BypassPermissions, false);
    for target in [
        e.sibling.join("work/src/lib.rs"),
        e.tasks.join("s1/.gates/1/work/a"),
        e.tasks.join("s2/t1/work/a"),
        e.tasks.join("x"),
    ] {
        assert_deny_with(&write(&p, &target, &e.work), "a sidekick cannot write");
        let cmd = format!("echo x > {}", target.display());
        assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot write");
    }
    // Its own task directory is not denied: notes/ is outside work/, so it asks.
    let attended = e.worker(PermissionMode::Default, false);
    assert_ask(&write(&attended, &e.task.join("notes/x"), &e.work));
}

#[test]
fn worker_read_outside_task_asks() {
    let e = Env::new();
    let p = e.worker(PermissionMode::Default, false);
    assert_ask(&read(&p, &e.base.join("elsewhere/x"), &e.work));
    assert_ask(&read(&p, &e.repo.join("src/main.rs"), &e.work));
    assert_ask(&read(&p, &e.sibling.join("work/a"), &e.work));
    assert_ask(&call(
        &p,
        "Grep",
        json!({ "pattern": "x", "path": e.base.join("elsewhere").to_str().unwrap() }),
        &e.work,
    ));
    // Bash reads outside the task directory ask too, by path and by `..`.
    assert_ask(&bash(
        &p,
        &format!("cat {}", e.repo.join("a").display()),
        &e.work,
    ));
    assert_ask(&bash(&p, "cat ../../t2/work/a", &e.work));
    // Inside: allowed.
    assert_eq!(
        read(&p, &e.work.join("src/lib.rs"), &e.work),
        Decision::Allow
    );
    assert_eq!(bash(&p, "cat ../notes/log", &e.work), Decision::Allow);
}

#[test]
fn worker_toolchain_read_is_allowed_but_secret_is_not() {
    let e = Env::new();
    let p = e.worker(PermissionMode::Default, false);
    assert_eq!(
        read(&p, &e.home.join(".cargo/registry/src/x/lib.rs"), &e.work),
        Decision::Allow
    );
    assert_eq!(
        read(&p, Path::new("/usr/include/stdio.h"), &e.work),
        Decision::Allow
    );
    for not_allowed in [
        e.home.join(".cargo/credentials.toml"),
        e.home.join(".cache/huggingface/token"),
        e.home.join(".cache/pip/huggingface/token"),
        e.home.join(".cache/pip/token"),
        e.home.join(".cargo/registry/x/.env"),
        e.home.join(".cargo/registry/x/server.pem"),
        e.home.join(".cargo/registry/x/prod.tfvars"),
        e.home.join(".cache/other/x"),
        e.home.join(".cache/x"),
    ] {
        let d = read(&p, &not_allowed, &e.work);
        assert_ne!(d, Decision::Allow, "{}", not_allowed.display());
    }
}

#[test]
fn allow_rule_does_not_match_outside_task_dir() {
    let e = Env::new();
    let lead = e.lead(&["Bash(cargo test:*)"], PermissionMode::Default, false);
    let p = e.worker_from(&lead, &Capabilities::default());
    assert_eq!(bash(&p, "cargo test", &e.work), Decision::Allow);
    assert_ask(&bash(&p, "cargo test", &e.base.join("elsewhere")));
    // In a sibling task's directory a command that is not read-only is a write there.
    assert_deny_with(
        &bash(&p, "cargo test", &e.sibling.join("work")),
        "a sidekick cannot write",
    );
    assert_ask(&bash(
        &p,
        &format!(
            "cargo test --manifest-path {}/Cargo.toml",
            e.base.join("elsewhere").display()
        ),
        &e.work,
    ));
    assert_ask(&bash(&p, "cd .. && cargo test", &e.work));
    assert_deny_with(
        &bash(&p, "cd ../.. && cargo test", &e.work),
        "a sidekick cannot write",
    );
}

#[test]
fn capability_deny_narrows() {
    let e = Env::new();
    let lead = e.lead(&["Bash(curl:*)"], PermissionMode::Default, false);
    let caps = Capabilities {
        deny: vec!["Bash(curl:*)".into()],
    };
    let p = e.worker_from(&lead, &caps);
    assert_deny(&bash(&p, "curl https://example.com", &e.work));
    assert_eq!(p.mode, lead.mode);
    assert_eq!(p.unattended, lead.unattended);
    assert_eq!(p.project_root, e.work);
}

#[test]
fn delegation_tools_are_allowed_unattended() {
    let e = Env::new();
    let p = e.lead(&[], PermissionMode::Default, true);
    assert_eq!(
        LEAD_TOOLS,
        ["Plan", "Delegate", "TaskReview", "ReadDiff", "Landing"]
    );
    for tool in LEAD_TOOLS {
        assert_eq!(
            call(&p, tool, json!({}), &e.repo),
            Decision::Allow,
            "{tool}"
        );
    }
}

#[test]
fn deny_rule_still_beats_harness_tool() {
    let e = Env::new();
    let p = e.lead_with(&[], &["Delegate"], PermissionMode::BypassPermissions, false);
    assert_deny(&call(&p, "Delegate", json!({}), &e.repo));
}

#[test]
fn report_is_allowed_for_worker_only() {
    let e = Env::new();
    let w = e.worker(PermissionMode::Default, true);
    assert_eq!(call(&w, "Report", json!({}), &e.work), Decision::Allow);
    let lead = e.lead(&[], PermissionMode::Default, true);
    assert_unattended_deny(&call(&lead, "Report", json!({}), &e.repo));
}

#[test]
fn worker_cannot_call_lead_tools() {
    let e = Env::new();
    let lead = e.lead(
        &["Delegate", "Plan"],
        PermissionMode::BypassPermissions,
        false,
    );
    let w = e.worker_from(&lead, &Capabilities::default());
    for tool in LEAD_TOOLS {
        assert_deny_with(
            &call(&w, tool, json!({}), &e.work),
            "a sidekick cannot delegate",
        );
    }
}

#[test]
fn overlay_write_root_allows_takeover_writes_only_there() {
    let e = Env::new();
    let base = e.lead(&[], PermissionMode::AcceptEdits, false);
    let overlay = PolicyOverlay::default();
    // Before the takeover the task's work/ is outside the project.
    assert_ask(&edit(
        &overlay.apply(&base, None),
        &e.work.join("src/lib.rs"),
        &e.repo,
    ));
    overlay.set_write_roots(vec![e.work.clone()]);
    let p = overlay.apply(&base, None);
    assert_eq!(p.extra_write_roots, vec![e.work.clone()]);
    assert_eq!(
        edit(&p, &e.work.join("src/lib.rs"), &e.repo),
        Decision::Allow
    );
    assert_eq!(
        edit(&p, &e.repo.join("src/main.rs"), &e.repo),
        Decision::Allow
    );
    assert_ask(&edit(&p, &e.sibling.join("work/a"), &e.repo));
    // M0's protected names apply relative to the write root.
    assert_ask(&edit(&p, &e.work.join(".githooks/pre-commit"), &e.repo));
    assert_ask(&edit(&p, &e.work.join(".git/config"), &e.repo));
    // A cleared overlay takes effect on the next call.
    overlay.set_write_roots(Vec::new());
    assert_ask(&edit(
        &overlay.apply(&base, None),
        &e.work.join("src/lib.rs"),
        &e.repo,
    ));
}

#[test]
fn lead_git_in_a_task_dir_asks_even_inside_a_write_root() {
    let e = Env::new();
    for unattended in [false, true] {
        let base = e.lead(&["Bash(git *)"], PermissionMode::AcceptEdits, unattended);
        let overlay = PolicyOverlay::default();
        overlay.set_write_roots(vec![e.work.clone()]);
        let p = overlay.apply(&base, None);
        // Control: read-only git in the project root runs.
        assert_eq!(bash(&p, "git status", &e.repo), Decision::Allow);
        let work = e.work.display().to_string();
        for (cmd, cwd) in [
            ("git status".to_string(), e.work.clone()),
            (format!("git -C {work} log"), e.repo.clone()),
            (format!("git --git-dir={work}/.git log"), e.repo.clone()),
            (format!("git --work-tree={work} status"), e.repo.clone()),
            (format!("cd {work} && git diff"), e.repo.clone()),
        ] {
            let d = bash(&p, &cmd, &cwd);
            if unattended {
                assert_unattended_deny(&d);
            } else {
                assert_ask(&d);
            }
        }
        // A non-git read in the write root is unaffected.
        assert_eq!(bash(&p, "ls src", &e.work), Decision::Allow);

        // Where M0 alone would run it: a tasks root inside the project root, and git in a
        // task directory with no `.git` of its own on the way up.
        fs::create_dir_all(e.base.join(".git")).unwrap();
        let mut wide = e.lead(&["Bash(git *)"], PermissionMode::Default, unattended);
        wide.project_root = e.base.clone();
        let notes = e.task.join("notes");
        let without = Policy {
            tasks_dir: None,
            ..wide.clone()
        };
        assert_eq!(
            bash(&without, "git log", &notes),
            Decision::Allow,
            "M0 alone"
        );
        let d = bash(&wide, "git log", &notes);
        if unattended {
            assert_unattended_deny(&d);
        } else {
            assert_ask(&d);
        }
    }
}

#[test]
fn grants_write_one_rule_per_subcommand_and_refuse_bare_shell() {
    let e = Env::new();
    let base = e.lead(&[], PermissionMode::Default, false);
    let overlay = PolicyOverlay::default();
    overlay
        .add_exact("cargo test -p x && cargo fmt --check", GrantScope::Session)
        .unwrap();
    let p = overlay.apply(&base, None);
    let added: Vec<String> = p
        .allow
        .iter()
        .map(|r| format!("{}({})", r.tool, r.spec.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(added, ["Bash(cargo test -p x)", "Bash(cargo fmt --check)"]);
    assert_eq!(bash(&p, "cargo test -p x", &e.repo), Decision::Allow);
    assert_eq!(bash(&p, "cargo fmt --check", &e.repo), Decision::Allow);
    // Exact: nothing more.
    assert_ask(&bash(&p, "cargo test -p y", &e.repo));
    assert_ask(&bash(&p, "cargo test -p x --release", &e.repo));

    for refused in [
        "bash",
        "sh",
        "cargo test && zsh",
        "bash -c 'cargo test'",
        "eval cargo test",
        "echo $(id)",
        "cargo test $X",
        "rm *",
        "cargo test 'a b'",
        "if true; then",
        "",
    ] {
        assert!(
            overlay.add_exact(refused, GrantScope::Session).is_err(),
            "{refused:?} must be refused"
        );
    }
    // Refusals add nothing.
    assert_eq!(overlay.apply(&base, None).allow.len(), 2);
}

#[test]
fn task_grant_does_not_apply_to_another_task() {
    let e = Env::new();
    let base = e.lead(&[], PermissionMode::Default, false);
    let overlay = PolicyOverlay::default();
    overlay
        .add_exact("cargo build", GrantScope::Task(TaskId(1)))
        .unwrap();
    assert_eq!(
        bash(
            &overlay.apply(&base, Some(TaskId(1))),
            "cargo build",
            &e.repo
        ),
        Decision::Allow
    );
    assert_ask(&bash(
        &overlay.apply(&base, Some(TaskId(2))),
        "cargo build",
        &e.repo,
    ));
    assert_ask(&bash(&overlay.apply(&base, None), "cargo build", &e.repo));
    // A session grant applies to every task and to the lead.
    overlay.add_exact("cargo doc", GrantScope::Session).unwrap();
    for task in [None, Some(TaskId(1)), Some(TaskId(2))] {
        assert_eq!(
            bash(&overlay.apply(&base, task), "cargo doc", &e.repo),
            Decision::Allow
        );
    }
}

#[test]
fn unattended_worker_turns_ask_into_deny() {
    let e = Env::new();
    let p = e.worker(PermissionMode::Default, true);
    assert_unattended_deny(&read(&p, &e.base.join("elsewhere/x"), &e.work));
    assert_unattended_deny(&bash(&p, "cargo build", &e.work));
    assert_unattended_deny(&write(&p, &e.task.join("notes/x"), &e.work));
}

#[test]
fn policy_equality_and_constructor() {
    let e = Env::new();
    let a = Policy::new(PermissionMode::Default, false, &e.repo, &e.home, &e.fusor);
    let b = Policy {
        mode: PermissionMode::Default,
        ..Policy::new(PermissionMode::Plan, false, &e.repo, &e.home, &e.fusor)
    };
    assert_eq!(a, b);
    assert!(a.worker.is_none() && a.extra_write_roots.is_empty() && a.tasks_dir.is_none());
}

#[test]
fn policy_hash_changes_when_settings_change() {
    let e = Env::new();
    let paths = ConfigPaths {
        home: e.home.clone(),
        claude_dir: e.home.join(".claude"),
        fusor_dir: e.fusor.clone(),
        managed_dir: Some(e.base.join("managed")),
        cwd: e.repo.clone(),
        project_root: e.repo.clone(),
        tasks_dir: e.tasks.clone(),
    };
    let first = hash_policy_files(&paths, &e.repo);
    for f in [
        e.home.join(".claude/settings.json"),
        e.fusor.join("settings.json"),
        e.fusor.join("trust.json"),
        e.repo.join(".claude/settings.json"),
        e.repo.join(".claude/settings.local.json"),
        e.repo.join(".fusor/settings.json"),
        e.base.join("managed/managed-settings.json"),
    ] {
        assert!(first.contains_key(&f), "covers {}", f.display());
    }
    // Creating, changing and deleting each file changes the hashes.
    let mut prev = first;
    for f in [
        e.repo.join(".claude/settings.json"),
        e.fusor.join("trust.json"),
        e.base.join("managed/managed-settings.d/10-x.json"),
    ] {
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f, "{}").unwrap();
        let created = hash_policy_files(&paths, &e.repo);
        assert_ne!(created, prev, "creating {}", f.display());
        fs::write(&f, r#"{"permissions":{"allow":["Bash"]}}"#).unwrap();
        let changed = hash_policy_files(&paths, &e.repo);
        assert_ne!(changed, created, "changing {}", f.display());
        assert_eq!(changed, hash_policy_files(&paths, &e.repo), "stable");
        prev = changed;
    }
    fs::remove_file(e.fusor.join("trust.json")).unwrap();
    assert_ne!(hash_policy_files(&paths, &e.repo), prev, "deleting");
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[test]
fn toolchain_secrets_cover_spike_17_names() {
    for name in [
        ".env",
        "a/.ENV",
        ".env.local",
        ".envrc",
        "certs/server.pem",
        "x.KEY",
        "a.p12",
        "a.pfx",
        "a.jks",
        "a.keystore",
        "a.ppk",
        "prod.tfvars",
        "id_rsa",
        "id_ed25519",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        "credentials",
        "credentials.json",
        ".ssh/config",
        "x/.gnupg/pubring.kbx",
        ".aws/config",
        ".docker/config.json",
        "lib.rs",
        "Cargo.toml",
        "id_rsa.pub",
        "README.md",
    ] {
        let p = Path::new(name);
        if fusor_git::secret::is_secret_name(p) {
            assert!(fusor_policy::is_toolchain_secret(p), "{name}");
        }
    }
    assert!(fusor_policy::is_toolchain_secret(Path::new(
        "/x/huggingface/token"
    )));
    assert!(fusor_policy::is_toolchain_secret(Path::new("/x/Token")));
    assert!(!fusor_policy::is_toolchain_secret(Path::new("/x/lib.rs")));
}
