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
        // The file most commands below operate on.
        fs::write(work.join("f"), "x").unwrap();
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

    fn paths(&self) -> ConfigPaths {
        ConfigPaths {
            home: self.home.clone(),
            claude_dir: self.home.join(".claude"),
            fusor_dir: self.fusor.clone(),
            managed_dir: Some(self.base.join("managed")),
            cwd: self.repo.clone(),
            project_root: self.repo.clone(),
            tasks_dir: self.tasks.clone(),
        }
    }

    fn worker_from(&self, base: &Policy, caps: &Capabilities) -> Policy {
        Policy::for_worker(
            base,
            &self.task,
            &self.work,
            &self.paths(),
            &self.repo,
            caps,
        )
        .expect("capability rules parse")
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
        ..Capabilities::default()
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
fn overlay_gives_a_lead_the_supervisors_tasks_root() {
    let e = Env::new();
    let base = Policy {
        tasks_dir: None,
        ..e.lead(&["Bash(git *)"], PermissionMode::AcceptEdits, true)
    };
    let overlay = PolicyOverlay::default();
    overlay.set_write_roots(vec![e.work.clone()]);
    // Without it, the Ruling 79 ask is missing.
    let reason = |p: &Policy| match bash(p, "git status", &e.work) {
        Decision::Deny { reason } => reason,
        other => panic!("expected Deny, got {other:?}"),
    };
    assert!(!reason(&overlay.apply(&base, None)).contains("a task directory"));
    overlay.set_tasks_dir(Some(e.tasks.clone()));
    let p = overlay.apply(&base, None);
    assert_eq!(p.tasks_dir.as_deref(), Some(e.tasks.as_path()));
    assert!(reason(&p).contains("a task directory whose git config a sidekick wrote"));
    // The supervisor's tasks root wins over one the policy holds (review m7).
    let other = e.base.join("elsewhere");
    let own = Policy {
        tasks_dir: Some(other.clone()),
        ..base.clone()
    };
    assert_eq!(
        overlay.apply(&own, None).tasks_dir.as_deref(),
        Some(e.tasks.as_path())
    );
    // With none set, the policy's own is kept.
    overlay.set_tasks_dir(None);
    assert_eq!(overlay.apply(&own, None).tasks_dir, Some(other));
    assert_eq!(overlay.apply(&base, None).tasks_dir, None);
}

#[test]
fn overlay_base_replaces_the_policy_from_the_next_call() {
    let e = Env::new();
    let base = e.lead(&["Bash(git *)"], PermissionMode::AcceptEdits, false);
    let overlay = PolicyOverlay::default();
    overlay.set_write_roots(vec![e.work.clone()]);
    overlay.set_tasks_dir(Some(e.tasks.clone()));
    assert_eq!(
        bash(&overlay.apply(&base, None), "git log", &e.repo),
        Decision::Allow
    );
    // A rebuilt policy with a new deny rule takes the session's place from the next call,
    // and the overlay's own additions still apply over it (Ruling 87, amended 2026-11-13).
    let mut rebuilt = base.clone();
    rebuilt.deny.push(
        fusor_policy::parse_rule(
            "Bash(git log)",
            RuleOrigin {
                scope: Scope::User,
                base_dir: e.repo.clone(),
            },
        )
        .unwrap(),
    );
    overlay.set_base(Some(rebuilt));
    let p = overlay.apply(&base, None);
    assert!(matches!(
        bash(&p, "git log", &e.repo),
        Decision::Deny { .. }
    ));
    assert_eq!(p.extra_write_roots, vec![e.work.clone()]);
    assert_eq!(p.tasks_dir.as_deref(), Some(e.tasks.as_path()));
    // Cleared, the session's own policy applies again.
    overlay.set_base(None);
    assert_eq!(
        bash(&overlay.apply(&base, None), "git log", &e.repo),
        Decision::Allow
    );
}

#[test]
fn lead_writes_under_the_tasks_root_ask_in_every_mode() {
    let e = Env::new();
    for unattended in [false, true] {
        for mode in [
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::BypassPermissions,
        ] {
            let base = e.lead(
                &[
                    "Write(**)",
                    "Edit(**)",
                    "Bash(cp *)",
                    "Bash(echo *)",
                    "Bash(rm *)",
                    "Bash(rmdir *)",
                    "Bash(find *)",
                    "Bash(touch *)",
                    "Bash(mkdir *)",
                    "Bash(chmod *)",
                    "Bash(truncate *)",
                    "Bash(curl *)",
                    "Bash(unzip *)",
                    "Bash(patch *)",
                ],
                mode,
                unattended,
            );
            let overlay = PolicyOverlay::default();
            overlay.set_write_roots(vec![e.work.clone()]);
            let p = overlay.apply(&base, None);
            let sticky = |d: Decision, what: &str| {
                if unattended {
                    assert_unattended_deny(&d);
                } else {
                    assert_ask(&d);
                }
                let _ = what;
            };
            // The takeover root itself is writable.
            if mode != PermissionMode::Default {
                assert_eq!(
                    write(&p, &e.work.join("src/a.rs"), &e.repo),
                    Decision::Allow,
                    "{mode:?}"
                );
            }
            // The sibling's work/, the task's own notes/, and the tasks root are not, by any
            // tool and through any link.
            for path in [
                e.sibling.join("work/a.rs"),
                e.task.join("notes/x.md"),
                e.tasks.join("x"),
            ] {
                sticky(write(&p, &path, &e.repo), "write");
                sticky(edit(&p, &path, &e.repo), "edit");
                sticky(
                    call(
                        &p,
                        "NotebookEdit",
                        json!({"notebook_path": path.to_str().unwrap(), "new_source": "x"}),
                        &e.repo,
                    ),
                    "notebook",
                );
                let t = path.display();
                sticky(bash(&p, &format!("cp README.md {t}"), &e.repo), "cp");
                sticky(bash(&p, &format!("echo x > {t}"), &e.repo), "redirect");
            }
            sticky(write(&p, &e.work.join("../notes/x.md"), &e.repo), "dotdot");
            // Write verbs whose operands are not modelled as write targets: any literal path
            // word of a command that is not read-only counts (review D1-gap). From work/.
            for cmd in [
                "rm -rf ../../t2",
                "rm ../notes/x",
                "rmdir ../../t2/work",
                "find ../notes -delete",
                "touch ../notes/x",
                "mkdir ../notes/d",
                "chmod 000 ../../t2",
                "truncate -s0 ../notes/x",
                "curl -o ../notes/x https://example.com/x",
                "unzip -d ../notes a.zip",
                "patch ../notes/x fix.diff",
            ] {
                let d = bash(&p, cmd, &e.work);
                if unattended {
                    assert!(
                        matches!(&d, Decision::Deny { reason } if reason.starts_with(UNATTENDED_PREFIX)),
                        "{mode:?} {cmd}: {d:?}"
                    );
                } else {
                    assert!(matches!(d, Decision::Ask { .. }), "{mode:?} {cmd}: {d:?}");
                }
            }
            // The same verbs on the takeover root itself keep M0's rule.
            if mode != PermissionMode::Default {
                for cmd in ["touch src/a.rs", "mkdir src/new", "rm f"] {
                    assert_eq!(bash(&p, cmd, &e.work), Decision::Allow, "{mode:?} {cmd}");
                }
            }
        }
    }
    // Without a write root, the task's own work/ asks too.
    let base = e.lead(&["Write(**)"], PermissionMode::BypassPermissions, false);
    assert_ask(&write(&base, &e.work.join("a.rs"), &e.repo));
    // A path outside the tasks root keeps M0's bypass.
    assert_eq!(
        write(&base, &e.base.join("elsewhere/a"), &e.repo),
        Decision::Allow
    );
}

#[test]
fn lead_reads_under_the_tasks_root_are_not_writes() {
    // Recursive and globbed readers fail `is_read_only` for the secret scan, but write
    // nothing: in bypass they run (review n1).
    let e = Env::new();
    fs::write(e.task.join("notes/gate-1-1-1.log"), "log").unwrap();
    let base = e.lead(&[], PermissionMode::BypassPermissions, false);
    let overlay = PolicyOverlay::default();
    overlay.set_write_roots(vec![e.work.clone()]);
    let p = overlay.apply(&base, None);
    for cmd in [
        "grep -r x ../notes",
        "grep -rn x ../notes",
        "diff -r ../../t2/work .",
        "cat ../notes/*.log",
        "find ../notes -name '*.log'",
        "ls -R ../../t2",
    ] {
        assert_eq!(bash(&p, cmd, &e.work), Decision::Allow, "{cmd}");
    }
    for cmd in [
        "find ../notes -delete",
        "find ../notes -exec rm {} +",
        "find ../notes -fprint ../notes/out",
        "sort -o ../notes/x ../notes/y",
        // GNU long options abbreviate (PRRT_kwDOVnmkic63JT0k).
        "sort --out=../../t2/work/x ../notes/y",
        "sort --o=../../t2/work/x ../notes/y",
        "sort --output ../../t2/work/x ../notes/y",
        "sort -T ../../t2/work ../notes/y",
        "sort --temp=../../t2/work ../notes/y",
        "sort --compress-prog=gzip ../notes/y",
        "sort -no ../notes/x ../notes/y",
        // ripgrep's preprocessor runs a program on each file.
        "rg --pre ./x pat ../notes",
        "rg --pr=./x pat ../notes",
        "tree -o ../notes/x ../../t2",
    ] {
        assert_ask(&bash(&p, cmd, &e.work));
    }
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
    let paths = e.paths();
    let first = hash_policy_files(&paths, &e.repo, None);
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
        let created = hash_policy_files(&paths, &e.repo, None);
        assert_ne!(created, prev, "creating {}", f.display());
        fs::write(&f, r#"{"permissions":{"allow":["Bash"]}}"#).unwrap();
        let changed = hash_policy_files(&paths, &e.repo, None);
        assert_ne!(changed, created, "changing {}", f.display());
        assert_eq!(changed, hash_policy_files(&paths, &e.repo, None), "stable");
        prev = changed;
    }
    fs::remove_file(e.fusor.join("trust.json")).unwrap();
    assert_ne!(hash_policy_files(&paths, &e.repo, None), prev, "deleting");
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
    use fusor_git::secret::{SECRET_DIRS, SECRET_EXTENSIONS, SECRET_NAMES, SSH_KEYS};
    let secret = |p: &str| fusor_policy::is_toolchain_secret(Path::new(p));
    for name in SECRET_NAMES {
        assert!(secret(&format!("/x/{name}")), "{name}");
        assert!(secret(&format!("/x/{}", name.to_uppercase())), "{name}");
    }
    for ext in SECRET_EXTENSIONS {
        assert!(secret(&format!("/x/a.{ext}")), "{ext}");
    }
    for key in SSH_KEYS {
        assert!(secret(&format!("/x/{key}")), "{key}");
        assert!(secret(&format!("/x/{key}_work")), "{key}");
    }
    for dir in SECRET_DIRS {
        assert!(secret(&format!("/x/{dir}/a/b")), "{dir}");
    }
    assert!(secret("/x/.env.local"));
    assert!(secret("/x/huggingface/token"));
    assert!(secret("/x/Token"));
    assert!(!secret("/x/lib.rs"));
}

/// F1: a short option's value attached to it (`-C<dir>`, `-o<file>`) is a path, and so is
/// each `:` or `,` part of an `=` value.
#[test]
fn attached_short_option_values_are_paths() {
    let e = Env::new();
    let repo = e.repo.display().to_string();
    let elsewhere = e.base.join("elsewhere").display().to_string();
    for unattended in [false, true] {
        for mode in [PermissionMode::Default, PermissionMode::BypassPermissions] {
            let lead = e.lead(
                &["Bash(make:*)", "Bash(sort:*)", "Bash(cargo:*)"],
                mode,
                unattended,
            );
            let p = e.worker_from(&lead, &Capabilities::default());
            for cmd in [
                format!("make -C{repo}"),
                format!("gcc -o{repo}/x a.c"),
                format!("cmake -B{repo}/b"),
                format!("sort -o{repo}/x a"),
                format!("cargo build --target-dir={repo}/t"),
                format!("cargo build --out-dir=build:{repo}/t"),
                format!("cargo build --out-dir=build,{repo}/t"),
                // A value glued onto an option cluster.
                format!("tar -cvf{repo}/x.tar src"),
                format!("sort -uo{repo}/x a"),
                format!("pip install -qt{repo}/v x"),
            ] {
                assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot");
            }
            let d = bash(&p, &format!("make -C{elsewhere}"), &e.work);
            assert_ne!(d, Decision::Allow);
            if !unattended {
                assert_ask(&d);
            }
        }
    }
}

/// F2: the path limits hold in every mode, bypassPermissions included.
#[test]
fn worker_limits_hold_under_bypass() {
    let e = Env::new();
    let repo = e.repo.display().to_string();
    for unattended in [false, true] {
        let p = e.worker(PermissionMode::BypassPermissions, unattended);
        let check = |d: Decision, what: &str| {
            if unattended {
                assert!(
                    matches!(&d, Decision::Deny { .. }),
                    "{what}: expected Deny, got {d:?}"
                );
            } else {
                assert!(
                    matches!(&d, Decision::Ask { .. }),
                    "{what}: expected Ask, got {d:?}"
                );
            }
        };
        check(
            write(&p, &e.base.join("elsewhere/x"), &e.work),
            "write elsewhere",
        );
        check(write(&p, &e.task.join("notes/x"), &e.work), "write notes");
        check(
            read(&p, &e.repo.join("src/main.rs"), &e.work),
            "read the repo",
        );
        check(bash(&p, &format!("cat {repo}/a"), &e.work), "cat the repo");
        check(
            bash(&p, &format!("D={repo}; echo x > $D/x"), &e.work),
            "redirect through a variable",
        );
        check(
            bash(&p, &format!("touch $(echo {repo})/x"), &e.work),
            "argument through a substitution",
        );
        check(
            bash(&p, "echo x > ~+/../../t2/work/x", &e.work),
            "redirect through ~+",
        );
        check(
            bash(&p, "cp a ~+/../../t2/work/x", &e.work),
            "cp through ~+",
        );
        check(bash(&p, "rm *.o", &e.work), "glob argument of a writer");
        check(
            bash(&p, "cat < ~+/../../t2/work/a", &e.work),
            "input redirect through ~+",
        );
        check(
            bash(&p, &format!("D={repo}; cat < $D/x"), &e.work),
            "input redirect through a variable",
        );
        check(
            bash(&p, "xargs touch < list.txt", &e.work),
            "writer fed on stdin",
        );
        check(
            bash(&p, &format!("xargs touch <<< {repo}/x"), &e.work),
            "writer fed by a herestring",
        );
        check(bash(&p, "ls", &e.base.join("elsewhere")), "cwd outside");
        check(
            bash(
                &p,
                &format!("cd {} && ls", e.base.join("elsewhere").display()),
                &e.work,
            ),
            "cd outside",
        );
        // Inside work/, bypass still runs things.
        assert_eq!(bash(&p, "cargo build", &e.work), Decision::Allow);
        assert_eq!(write(&p, &e.work.join("a.rs"), &e.work), Decision::Allow);
    }
}

/// F2: a never-write path spelled in another Unicode normal form is still never-write.
#[test]
fn never_write_sees_through_unicode_normal_forms() {
    let e = Env::new();
    let nfc = e.base.join("rep\u{f6}");
    let nfd = e.base.join("repo\u{308}");
    fs::create_dir_all(nfc.join(".git")).unwrap();
    let lead = e.lead(&[], PermissionMode::BypassPermissions, false);
    let p = Policy::for_worker(
        &lead,
        &e.task,
        &e.work,
        &e.paths(),
        &nfc,
        &Capabilities::default(),
    )
    .unwrap();
    assert_deny_with(
        &write(&p, &nfd.join("x"), &e.work),
        "a sidekick cannot write",
    );
    assert_deny_with(
        &bash(&p, &format!("echo x > {}/x", nfd.display()), &e.work),
        "a sidekick cannot write",
    );
}

/// F3: naming a directory above a never-write path is an Ask, unless the command is a known
/// recursive writer.
#[test]
fn above_never_write_asks_unless_recursive_writer() {
    let e = Env::new();
    let lead = e.lead(
        &["Bash(npx:*)", "Bash(cargo:*)", "Bash(npm:*)"],
        PermissionMode::BypassPermissions,
        false,
    );
    let p = e.worker_from(&lead, &Capabilities::default());
    for cmd in [
        "npx vite build --base /",
        "npm run build -- --base=/",
        "cargo run -- /",
    ] {
        assert_ask(&bash(&p, cmd, &e.work));
    }
    let home = e.home.display().to_string();
    let base = e.base.display().to_string();
    for cmd in [
        "rm -rf ~".to_string(),
        format!("rm -r {home}"),
        format!("rm --recursive {base}"),
        format!("chmod -R 700 {base}"),
        format!("chown -R me {home}"),
        format!("chgrp -R me {home}"),
        format!("find {base} -delete"),
        format!("rsync -a --delete x/ {base}/"),
    ] {
        assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot write");
    }
}

/// F4: a capability rule that does not parse refuses the worker policy.
#[test]
fn malformed_capability_rule_is_refused() {
    let e = Env::new();
    let lead = e.lead(&["Bash(curl:*)"], PermissionMode::Default, false);
    let caps = Capabilities {
        deny: vec!["Bash(git push:*)".into(), "Bash(curl:*".into()],
        ..Capabilities::default()
    };
    let err = Policy::for_worker(&lead, &e.task, &e.work, &e.paths(), &e.repo, &caps)
        .expect_err("a malformed deny must not be dropped");
    assert!(err.to_string().contains("Bash(curl:*"), "{err}");
}

/// F5: the never-write list holds the real Claude config directory.
#[test]
fn worker_cannot_write_moved_claude_dir() {
    let e = Env::new();
    let alt = e.base.join("alt-claude");
    fs::create_dir_all(&alt).unwrap();
    let paths = ConfigPaths {
        claude_dir: alt.clone(),
        ..e.paths()
    };
    let lead = e.lead(&[], PermissionMode::BypassPermissions, false);
    let p = Policy::for_worker(
        &lead,
        &e.task,
        &e.work,
        &paths,
        &e.repo,
        &Capabilities::default(),
    )
    .unwrap();
    assert_deny_with(
        &write(&p, &alt.join("settings.json"), &e.work),
        "a sidekick cannot write",
    );
}

/// F6: the `--settings` flag file is hashed.
#[test]
fn policy_hash_covers_the_flag_file() {
    let e = Env::new();
    let flag = e.base.join("flag-settings.json");
    fs::write(&flag, "{}").unwrap();
    let paths = e.paths();
    let before = hash_policy_files(&paths, &e.repo, Some(&flag));
    assert!(before.contains_key(&flag));
    fs::write(&flag, r#"{"permissions":{"allow":["Bash"]}}"#).unwrap();
    assert_ne!(hash_policy_files(&paths, &e.repo, Some(&flag)), before);
    // Relative to cwd, as the loader reads it.
    let rel = hash_policy_files(&paths, &e.repo, Some(Path::new("../flag-settings.json")));
    assert!(rel.keys().any(|k| k.ends_with("flag-settings.json")));
}

/// F7: a write through a link loop is denied, even in bypass.
#[test]
fn worker_write_through_a_link_loop_is_denied() {
    let e = Env::new();
    std::os::unix::fs::symlink(e.work.join("loop"), e.work.join("loop")).unwrap();
    let p = e.worker(PermissionMode::BypassPermissions, false);
    // A file tool meets M0's Sticky check for an unresolvable link first.
    assert_ask(&write(&p, &e.work.join("loop/x"), &e.work));
    // A command run where the link leads cannot be placed, so it is denied.
    assert_deny_with(
        &bash(&p, "cd loop/x && touch a", &e.work),
        "a sidekick cannot write",
    );
}

/// F7: Ruling 79's Ask holds under bypass, and `cd` targets are read through their links.
#[test]
fn lead_git_in_a_task_dir_asks_under_bypass_and_through_cd_links() {
    let e = Env::new();
    fs::create_dir_all(e.base.join(".git")).unwrap();
    fs::create_dir_all(e.task.join("notes/sub")).unwrap();
    std::os::unix::fs::symlink(e.task.join("notes/sub"), e.base.join("lnk")).unwrap();
    for mode in [PermissionMode::BypassPermissions, PermissionMode::Default] {
        let mut p = e.lead(&["Bash(git *)", "Bash(cd:*)"], mode, false);
        p.project_root = e.base.clone();
        assert_ask(&bash(&p, "git log", &e.task.join("notes")));
        // `lnk/..` is `base` as written, and `notes` through the link.
        assert_ask(&bash(&p, "cd lnk/.. && git log", &e.base));
        let without = Policy {
            tasks_dir: None,
            ..p.clone()
        };
        assert_eq!(
            bash(&without, "cd lnk/.. && git log", &e.base),
            Decision::Allow,
            "M0 alone"
        );
    }
}

/// F7: an allow rule approves an edit inside the task directory only from a cwd inside it.
#[test]
fn worker_allow_rule_needs_cwd_inside_task() {
    let e = Env::new();
    let lead = e.lead(&["Edit"], PermissionMode::Default, false);
    let p = e.worker_from(&lead, &Capabilities::default());
    let notes = e.task.join("notes/x");
    assert_eq!(write(&p, &notes, &e.work), Decision::Allow);
    assert_ask(&write(&p, &notes, &e.base.join("elsewhere")));
}

/// A path a command only reads is denied as "cannot reach", not "cannot write".
#[test]
fn never_write_reason_names_reach_for_non_write_operands() {
    let e = Env::new();
    let p = e.worker(PermissionMode::BypassPermissions, false);
    let repo = e.repo.display().to_string();
    match bash(&p, &format!("cat $X {repo}/a"), &e.work) {
        Decision::Deny { reason } => {
            assert!(reason.starts_with("a sidekick cannot reach"), "{reason}")
        }
        d => panic!("expected Deny, got {d:?}"),
    }
    match bash(&p, &format!("cp src/a {repo}/x"), &e.work) {
        Decision::Deny { reason } => {
            assert!(reason.starts_with("a sidekick cannot write"), "{reason}")
        }
        d => panic!("expected Deny, got {d:?}"),
    }
}

/// Asserts Sticky: Ask attended under bypass, Deny unattended under Default.
#[track_caller]
fn assert_sticky(e: &Env, allow: &[&str], cmd: &str) {
    let bypass = e.worker_from(
        &e.lead(allow, PermissionMode::BypassPermissions, false),
        &Capabilities::default(),
    );
    let d = bash(&bypass, cmd, &e.work);
    assert!(
        matches!(d, Decision::Ask { .. }),
        "{cmd}: bypass attended: {d:?}"
    );
    let du = e.worker_from(
        &e.lead(allow, PermissionMode::Default, true),
        &Capabilities::default(),
    );
    let d = bash(&du, cmd, &e.work);
    assert!(
        matches!(d, Decision::Deny { .. }),
        "{cmd}: unattended: {d:?}"
    );
}

#[track_caller]
fn assert_allowed_du(e: &Env, allow: &[&str], cmd: &str) {
    let du = e.worker_from(
        &e.lead(allow, PermissionMode::Default, true),
        &Capabilities::default(),
    );
    assert_eq!(bash(&du, cmd, &e.work), Decision::Allow, "{cmd}");
}

/// A: a sed script is judged by an allowlist of commands that cannot write or run.
#[test]
fn sed_scripts_are_allowlisted() {
    let e = Env::new();
    let allow = ["Bash(sed:*)"];
    for cmd in [
        "sed -n 5p f",
        "sed 's/a/b/g' f",
        "sed -i 's/a/b/' f",
        "sed -n '/x/,/y/p' f",
        "sed -n '/x/p' f",
        "sed -e 1d -e '$d' f",
        "sed -ne 's/a/b/2p' f",
        "sed 'y/abc/xyz/;/x/!d;3q' f",
        "sed -E 's|/usr|/opt|gI' f",
        "sed '1~2{p;n}' f",
    ] {
        assert_allowed_du(&e, &allow, cmd);
    }
    for cmd in [
        "sed 's/a/b/w x' f",
        "sed 's/a/b/e' f",
        "sed 'w x' f",
        "sed 'W x' f",
        "sed 'e ls' f",
        "sed 'r /etc/passwd' f",
        "sed 'R /etc/passwd' f",
        "sed -f script.sed f",
        "sed -e 1d -e 'w out' f",
        "sed '$!N;s/a/b/w out' f",
        "sed ':a;N;ba' f",
    ] {
        assert_sticky(&e, &allow, cmd);
    }
}

/// A: an awk program that cannot write or run is a reader; its files are still checked.
#[test]
fn awk_programs_are_judged() {
    let e = Env::new();
    let allow = ["Bash(awk:*)"];
    assert_allowed_du(&e, &allow, "awk '{print $2}' f");
    assert_allowed_du(&e, &allow, "awk -F, '$1 > 5 {print $2}' f");
    for cmd in [
        "awk '{print > \"x\"}' f",
        "awk '{printf \"%s\", $1 >> \"x\"}' f",
        "awk 'BEGIN{system(\"ls\")}'",
        "awk '{getline x < \"/etc/passwd\"}' f",
        "awk '{print | \"sh\"}' f",
        "awk -f prog.awk f",
    ] {
        assert_sticky(&e, &allow, cmd);
    }
    let elsewhere = e.base.join("elsewhere/f").display().to_string();
    assert_sticky(&e, &allow, &format!("awk '{{print}}' {elsewhere}"));
}

/// A: inline interpreter code is always Sticky, whatever the allow rules say.
#[test]
fn inline_interpreter_code_is_sticky() {
    let e = Env::new();
    let allow = [
        "Bash(python3:*)",
        "Bash(perl:*)",
        "Bash(node:*)",
        "Bash(ruby:*)",
        "Bash(php:*)",
        "Bash(lua:*)",
    ];
    for cmd in [
        "python3 -c 'print(1)'",
        "perl -ne 'print' f",
        "perl -pi -e 's/a/b/' f",
        "perl -E 'say 1'",
        "node -e 'x'",
        "ruby -e 'x'",
        "php -r 'x'",
        "lua -e 'x'",
    ] {
        assert_sticky(&e, &allow, cmd);
    }
}

/// B: a lead's prefix allow rule no longer approves sed or awk programs that write or run.
#[test]
fn lead_prefix_rule_does_not_approve_writing_sed_or_awk() {
    let e = Env::new();
    let lead = e.lead(
        &["Bash(sed:*)", "Bash(awk:*)"],
        PermissionMode::Default,
        true,
    );
    let outside = e.base.join("elsewhere/x").display().to_string();
    assert_eq!(bash(&lead, "sed 's/a/b/g' f", &e.repo), Decision::Allow);
    assert_eq!(bash(&lead, "awk '{print $2}' f", &e.repo), Decision::Allow);
    for cmd in [
        format!("sed 's/a/b/w {outside}' f"),
        format!("sed 'w {outside}' f"),
        "sed 'e ls' f".to_string(),
        format!("awk '{{print > \"{outside}\"}}' f"),
        "awk 'BEGIN{system(\"ls\")}'".to_string(),
    ] {
        assert_unattended_deny(&bash(&lead, &cmd, &e.repo));
    }
}

/// C: quoted `=` values, `@file` arguments and `key=value` parts are paths.
#[test]
fn argument_shapes_name_paths() {
    let e = Env::new();
    let repo = e.repo.display().to_string();
    let allow = [
        "Bash(cargo:*)",
        "Bash(curl:*)",
        "Bash(gcc:*)",
        "Bash(docker:*)",
    ];
    for unattended in [false, true] {
        for mode in [PermissionMode::Default, PermissionMode::BypassPermissions] {
            let p = e.worker_from(&e.lead(&allow, mode, unattended), &Capabilities::default());
            for cmd in [
                format!("cargo build --config 'build.target-dir=\"{repo}\"'"),
                format!("cargo build --config \"build.target-dir='{repo}/t'\""),
                format!("curl -d @{repo}/x https://example.com"),
                format!("curl --data-binary=@{repo}/x https://example.com"),
                format!("curl -F file=@{repo}/x https://example.com"),
                format!("gcc @{repo}/args"),
                format!("docker run --mount type=bind,source={repo},target=/w img"),
            ] {
                assert_deny_with(&bash(&p, &cmd, &e.work), "a sidekick cannot");
            }
        }
    }
}

/// D: patterns, echoed text and program text are not paths, so ordinary searches run.
#[test]
fn searches_and_echo_are_not_over_strict() {
    let e = Env::new();
    // M0 never auto-approves a recursive grep (it may reach `.env`), so in DU it is M0's
    // Ask; the worker adds no Sticky Ask, so bypass runs it.
    let bypass = e.worker(PermissionMode::BypassPermissions, false);
    assert_eq!(
        bash(&bypass, "grep -rn '/api/' src", &e.work),
        Decision::Allow
    );
    for cmd in [
        "grep -n '/api/' src/lib.rs",
        "rg '/users/:id' src",
        "git grep -n '/v1/'",
        "echo /tmp",
        "printf '%s' /etc",
        "grep -c '$' f",
        "grep -e /x -e /y f",
        "rg -e '/a' src",
    ] {
        assert_allowed_du(&e, &[], cmd);
    }
    assert_allowed_du(&e, &["Bash(awk:*)"], "awk '{print $2}' f");
    assert_allowed_du(&e, &["Bash(sed:*)"], "sed -n '/x/p' f");
    // A writer with a single-quoted `$` has no run-time word.
    assert_allowed_du(&e, &["Bash(cargo:*)"], "cargo run -- 'x$1'");
    // File operands and pattern files are still checked.
    let elsewhere = e.base.join("elsewhere").display().to_string();
    let du = e.worker(PermissionMode::Default, true);
    for cmd in [
        format!("grep -rn '/api/' {elsewhere}"),
        format!("grep -f {elsewhere}/pats src"),
        format!("grep -e /x {elsewhere}/f"),
        format!("rg x {elsewhere}"),
    ] {
        assert_unattended_deny(&bash(&du, &cmd, &e.work));
    }
    // Single-quoted `$` is literal to the parse, so it is no run-time word.
    let c = &fusor_policy::split_commands("awk '{print $2}' f").unwrap()[0];
    assert!(!c.non_literal);
}

/// Round 4 A: an interpreter runs without a prompt only when its program is a literal file
/// in `work/` after allowlisted options.
#[test]
fn interpreters_need_a_program_file_in_work() {
    let e = Env::new();
    fs::create_dir_all(e.work.join("scripts")).unwrap();
    for f in ["script.py", "build.js", "scripts/test.sh", "t.pl", "f"] {
        fs::write(e.work.join(f), "x").unwrap();
    }
    let allow = [
        "Bash(python3:*)",
        "Bash(perl:*)",
        "Bash(node:*)",
        "Bash(bash:*)",
        "Bash(env:*)",
        "Bash(nice:*)",
        "Bash(cat:*)",
        "Bash(echo:*)",
    ];
    for cmd in [
        "python3 script.py",
        "python3 -u -W ignore script.py",
        "python3 -m pytest",
        "node build.js",
        "bash scripts/test.sh",
        "perl -w -I lib t.pl",
    ] {
        assert_allowed_du(&e, &allow, cmd);
    }
    let elsewhere = e.base.join("elsewhere").display().to_string();
    for cmd in [
        "echo 'import os' | python3 -".to_string(),
        "python3 - < f".to_string(),
        "echo x | perl".to_string(),
        "echo x | node -".to_string(),
        "cat f | python3".to_string(),
        "python3 <<< 'print(1)'".to_string(),
        "python3 /dev/stdin < f".to_string(),
        "python3 -c 'print(1)'".to_string(),
        "perl -ne 'print' f".to_string(),
        "node -e 'x'".to_string(),
        "env python3 -c 'x'".to_string(),
        "nice node -e 'x'".to_string(),
        "bash -c ls".to_string(),
        "bash".to_string(),
        "node --require ./x build.js".to_string(),
        format!("python3 {elsewhere}/s.py"),
        "python3 ../notes/s.py".to_string(),
        format!("perl -I{elsewhere} t.pl"),
    ] {
        assert_sticky(&e, &allow, &cmd);
    }
}

/// Round 4 A, lead side: a prefix rule approves an interpreter only with a file program;
/// an exact rule still approves its own command.
#[test]
fn lead_prefix_rule_needs_an_interpreter_file_program() {
    let e = Env::new();
    let lead = e.lead(
        &[
            "Bash(python3:*)",
            "Bash(node:*)",
            "Bash(cat:*)",
            "Bash(python3 -c print(1))",
        ],
        PermissionMode::Default,
        true,
    );
    assert_eq!(bash(&lead, "python3 script.py", &e.repo), Decision::Allow);
    assert_eq!(
        bash(&lead, "python3 -c 'print(1)'", &e.repo),
        Decision::Allow,
        "exact rule"
    );
    for cmd in [
        "python3 -c 'print(2)'",
        "cat f | python3",
        "python3 -",
        "node -e x",
    ] {
        assert_unattended_deny(&bash(&lead, cmd, &e.repo));
    }
}

/// Round 4 B and D: BSD `sed -i ''` and long-option prefixes.
#[test]
fn sed_bsd_suffix_and_long_prefixes() {
    let e = Env::new();
    let allow = ["Bash(sed:*)"];
    for cmd in [
        "sed -i '' 's/a/b/' f",
        "sed -i 's/a/b/' f",
        "sed -I '' -n 5p f",
    ] {
        assert_allowed_du(&e, &allow, cmd);
    }
    let lead = e.lead(&allow, PermissionMode::Default, true);
    for cmd in [
        "sed -i '' 'w /tmp/x' f",
        "sed -I '' 's/a/b/w /tmp/x' f",
        "sed -i '' 'e ls' f",
        "sed --e='w /tmp/x' f",
        "sed --e='w /tmp/x' p",
        "sed --exp 'w /tmp/x' f",
        "sed --f=s.sed f",
    ] {
        assert_sticky(&e, &allow, cmd);
        assert_unattended_deny(&bash(&lead, cmd, &e.repo));
    }
}

/// Round 4 C and E: gawk's program-loading and file-writing options and extensions, and
/// `||` is not a pipe.
#[test]
fn awk_options_extensions_and_or() {
    let e = Env::new();
    let allow = ["Bash(awk:*)", "Bash(gawk:*)"];
    assert_allowed_du(&e, &allow, "awk '$1 || $2 {print $1}' f");
    assert_allowed_du(&e, &allow, "awk -v n=1 -F: '{print $n}' f");
    let lead = e.lead(&allow, PermissionMode::Default, true);
    for cmd in [
        "awk -E prog.awk f",
        "awk -i inc '{print}' f",
        "awk -l lib '{print}' f",
        "awk --exec=prog.awk f",
        "awk --include inc '{print}' f",
        "awk --load lib '{print}' f",
        "awk --source '{print}' f",
        "awk '@include \"x\"; {print}' f",
        "awk '@load \"x\"' f",
        "awk '@namespace \"x\"' f",
        "gawk -o out '{print}' f",
        "awk '{print |& \"cat\"}' f",
        "awk '{\"date\" | getline d}' f",
    ] {
        assert_sticky(&e, &allow, cmd);
        assert_unattended_deny(&bash(&lead, cmd, &e.repo));
    }
}

/// Round 5 B1: a bracket expression may hold the delimiter, so `[/]` cannot hide a `w`;
/// and a BSD-reading script that sed would refuse passes only as an existing task file.
#[test]
fn sed_bracket_expressions_and_bsd_invalid_candidates() {
    let e = Env::new();
    fs::write(e.work.join("f"), "x").unwrap();
    let allow = ["Bash(sed:*)"];
    let repo = e.repo.display().to_string();
    let lead = e.lead(&allow, PermissionMode::Default, true);
    for cmd in [
        format!("sed -i '' 's/[/]/X/;w {repo}/x' f"),
        format!("sed -i '' '/[/]/w {repo}/x' f"),
        format!("sed -i '' 's/[^/]/X/;w {repo}/x' f"),
        format!("sed -i '' 's/[]/]/X/;w {repo}/x' f"),
        format!("sed -i '' 's/[[:alpha:]/]/X/;w {repo}/x' f"),
    ] {
        assert_sticky(&e, &allow, &cmd);
        assert_unattended_deny(&bash(&lead, &cmd, &e.repo));
    }
    assert_allowed_du(&e, &allow, "sed -i '' 's/a/b/g' f");
    assert_allowed_du(&e, &allow, "sed -i 's/[/]/X/g' f");
    // GNU reading: the script is safe and `f` an existing file; BSD reading: `f` is no
    // script. A non-script BSD candidate that is not an existing task file asks.
    assert_allowed_du(&e, &allow, "sed -i 's/a/b/' f");
    assert_sticky(&e, &allow, "sed -i 's/a/b/' missing");
}

/// Round 5 B2: gawk's indirect call (`@f(...)`) and any other `@`.
#[test]
fn awk_at_anywhere_is_a_hazard() {
    let e = Env::new();
    let allow = ["Bash(awk:*)"];
    let cmd = r#"awk 'BEGIN{f="sys" "tem"; @f("touch x")}'"#;
    assert_sticky(&e, &allow, cmd);
    let lead = e.lead(&allow, PermissionMode::Default, true);
    assert_unattended_deny(&bash(&lead, cmd, &e.repo));
    // A `"` inside a regex literal cannot hide an `@`: any `@` at all is a hazard.
    for cmd in [
        r#"awk 'BEGIN{x = /"/; f="sys" "tem"; @f("touch x")}'"#,
        r#"awk '/"/ { n++ } END { f="sys" "tem"; @f("touch x") }' f"#,
        r#"awk '{print "a@b"}' f"#,
    ] {
        assert_sticky(&e, &allow, cmd);
        assert_unattended_deny(&bash(&lead, cmd, &e.repo));
    }
}

/// Round 5 N1 and N2: runners, refused modules and more interpreters.
#[test]
fn runners_modules_and_more_interpreters() {
    let e = Env::new();
    fs::write(e.work.join("t.py"), "x").unwrap();
    let allow = [
        "Bash(uv:*)",
        "Bash(poetry:*)",
        "Bash(pipx:*)",
        "Bash(python3:*)",
        "Bash(pypy3:*)",
        "Bash(ipython:*)",
    ];
    for cmd in [
        "uv run python -c 'print(1)'",
        "poetry run python3 -c x",
        "pipx run --spec x python -c y",
        "python3 -m timeit 1",
        "python3 -mpdb t.py",
        "python3 -m code",
        "python3 -m cProfile t.py",
        "python3 -m profile t.py",
        "python3 -m asyncio",
        "pypy3 -c x",
        "ipython -c x",
        "ipython",
    ] {
        assert_sticky(&e, &allow, cmd);
    }
    for cmd in [
        "uv run python t.py",
        "poetry run pytest",
        "pypy3 t.py",
        "python3 -m pytest",
    ] {
        assert_allowed_du(&e, &allow, cmd);
    }
    let lead = e.lead(&allow, PermissionMode::Default, true);
    assert_unattended_deny(&bash(&lead, "uv run python -c x", &e.repo));
    assert_unattended_deny(&bash(&lead, "python3 -m timeit 1", &e.repo));
}

/// PR #35: an option before a runner's subcommand cannot hide the program it runs.
#[test]
fn runner_options_before_the_subcommand_are_sticky() {
    let e = Env::new();
    let allow = [
        "Bash(uv:*)",
        "Bash(poetry:*)",
        "Bash(pipx:*)",
        "Bash(hatch:*)",
        "Bash(uvx:*)",
    ];
    for cmd in [
        "uv -q run python3 -c 'print(1)'",
        "uv --quiet run python3 -c 'print(1)'",
        "poetry -v run python -c 'print(1)'",
        "hatch -v run python -c x",
        "hatch run python -c x",
        "uv tool run python -c x",
        "uvx python -c x",
    ] {
        assert_sticky(&e, &allow, cmd);
    }
    let lead = e.lead(&allow, PermissionMode::Default, true);
    assert_unattended_deny(&bash(&lead, "uv -q run python3 -c 'print(1)'", &e.repo));
    for cmd in [
        "uv run pytest",
        "uv sync",
        "uv pip install -e .",
        "poetry install",
    ] {
        assert_allowed_du(&e, &allow, cmd);
    }
}

/// PR #35: a Bash read of a toolchain directory is scanned for toolchain secrets, as the
/// file tools' reads are.
#[test]
fn bash_toolchain_directory_reads_skip_secret_files() {
    let e = Env::new();
    let sub = e.home.join(".cache/pip/subdir");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("token"), "secret").unwrap();
    let dir = sub.display().to_string();
    let du = e.worker(PermissionMode::Default, true);
    let bypass = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in [
        format!("rg . {dir}"),
        format!("ls {dir}"),
        format!("grep -r x {dir}"),
        format!("find {dir} -name token -exec cat {{}} ;"),
        format!("cat {dir}/*"),
        format!("cat {dir}/token"),
    ] {
        assert_ne!(bash(&du, &cmd, &e.work), Decision::Allow, "{cmd}");
        assert_ne!(bash(&bypass, &cmd, &e.work), Decision::Allow, "{cmd}");
    }
    // A toolchain directory holding no secret is still readable.
    let clean = e.home.join(".cache/pip/clean");
    fs::create_dir_all(&clean).unwrap();
    fs::write(clean.join("a.whl"), "x").unwrap();
    assert_eq!(
        bash(&du, &format!("rg x {}", clean.display()), &e.work),
        Decision::Allow
    );
}

#[test]
fn look_alike_names_get_no_reader_or_cd_exemption_under_the_tasks_root() {
    // Being a known reader, a `cd`, or `echo` (whose words are not paths) skips the
    // tasks-root write check, so those need the exact bare word: a look-alike that only the
    // fold or lowercasing turns into one is checked like any other command.
    let e = Env::new();
    fs::write(e.task.join("notes/x"), "x").unwrap();
    let base = e.lead(&[], PermissionMode::BypassPermissions, false);
    let overlay = PolicyOverlay::default();
    overlay.set_write_roots(vec![e.work.clone()]);
    let p = overlay.apply(&base, None);
    for cmd in ["cat ../notes/x", "cd ../notes", "echo ../notes/x"] {
        assert_eq!(bash(&p, cmd, &e.work), Decision::Allow, "{cmd}");
    }
    for cmd in [
        // Exact bare words only: `CAT` is not `cat` on a case-sensitive file system.
        "CAT ../notes/x",
        "\u{FF43}at ../notes/x",
        "\u{17F}tat ../notes/x",
        "\u{FF43}\u{FF44} ../notes",
        "\u{FF50}ushd ../notes",
        "\u{FF45}cho ../notes/x",
    ] {
        assert_ask(&bash(&p, cmd, &e.work));
    }
}

/// A never-write path matches in every form any fold gives: the case fold alone (around
/// the combining iota subscript it equates names the others keep apart), and NFKC (which
/// equates fullwidth letters).
#[test]
fn never_write_matches_in_every_fold() {
    let e = Env::new();
    for (root, spelled) in [
        ("\u{345}\u{301}", "\u{3B9}\u{301}"),
        ("repo2", "\u{FF52}\u{FF45}\u{FF50}\u{FF4F}2"),
    ] {
        let root = e.base.join(root);
        fs::create_dir_all(root.join(".git")).unwrap();
        let lead = e.lead(&[], PermissionMode::BypassPermissions, false);
        let p = Policy::for_worker(
            &lead,
            &e.task,
            &e.work,
            &e.paths(),
            &root,
            &Capabilities::default(),
        )
        .unwrap();
        let other = e.base.join(spelled);
        assert_deny_with(
            &write(&p, &other.join("x"), &e.work),
            "a sidekick cannot write",
        );
    }
}

/// A toolchain file the case fold names a secret stays one where NFKC would compose a
/// combining mark into the name.
#[test]
fn toolchain_secrets_match_in_either_fold() {
    use fusor_policy::is_toolchain_secret;
    assert!(is_toolchain_secret(Path::new("/hm/u/.cargo/id_rsa\u{300}")));
    assert!(is_toolchain_secret(Path::new("/hm/u/.cargo/.SSH/y")));
    assert!(is_toolchain_secret(Path::new("/hm/u/.cargo/\u{FF54}oken")));
}
/// A worker's `cd` writes nothing, so that is read from the name narrowly: a look-alike
/// that only the fold makes a `cd` has its words checked as writes.
#[test]
fn a_look_alike_cd_is_checked_as_a_write_in_a_worker() {
    let e = Env::new();
    let p = e.worker(PermissionMode::BypassPermissions, false);
    assert_ask(&bash(&p, "cd ../../t2", &e.work));
    assert_deny_with(
        &bash(&p, "\u{FF43}\u{FF44} ../../t2", &e.work),
        "a sidekick cannot write",
    );
}

/// Review B1 and P1: being a known reader, a `cd`, or a command whose words are not paths
/// skips the tasks-root write checks, so it is read from the exact bare word: an agent's
/// own `./nohup`, `./echo`, `./cat`, `/tmp/x/env` or a folded look-alike never earns it.
#[test]
fn exemptions_need_the_exact_bare_word() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    // A sidekick, from its work/, onto its sibling's work/.
    let p = e.worker(PermissionMode::BypassPermissions, false);
    let t = "../../t2/work/f";
    // `echo`'s words are not paths: the exact word keeps its exemption.
    assert_eq!(bash(&p, &format!("echo {t}"), &e.work), Decision::Allow);
    for cmd in [
        format!("./nohup echo {t}"),
        format!("./NOHUP echo {t}"),
        format!("./timeout 5 echo {t}"),
        format!("./env echo {t}"),
        format!("./nohup printf %s {t}"),
        format!("./echo {t}"),
        format!("/tmp/x/nohup echo {t}"),
        format!("./\u{FF45}cho {t}"),
    ] {
        let d = bash(&p, &cmd, &e.work);
        assert!(matches!(d, Decision::Deny { .. }), "{cmd}: {d:?}");
    }
    // A lead, onto a sibling task's file.
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let f = e.sibling.join("work/f");
    let f = f.display();
    for cmd in [
        format!("./nohup cat {f}"),
        format!("./nohup echo {f}"),
        format!("/tmp/x/nohup cat {f}"),
        format!("/tmp/env/env ./cat {f}"),
        format!("/tmp/x/nohup grep x {f}"),
        format!("/tmp/x/nohup ./cd {f}"),
        format!("./\u{FF43}at {f}"),
        format!("./\u{FF45}cho {f}"),
        format!("./\u{FF47}rep x {f}"),
        format!("\u{FF43}\u{FF44} {f}"),
        format!("\u{17F}tat {f}"),
        format!("./cat {f}"),
        format!("./echo {f}"),
        format!("./grep x {f}"),
        format!("./cd {f}"),
        format!("CD {f}"),
        format!("NOHUP cat {f}"),
        // A program's text is not a path only for the exact bare word.
        format!("./sed {f} a"),
        format!("SED {f} a"),
        format!("./rg {f} a"),
        // A `cd` past a path-qualified or folded wrapper is no `cd`.
        format!("./nohup cd {f}"),
        format!("NOHUP cd {f}"),
    ] {
        assert_ask(&bash(&p, &cmd, &e.repo));
    }
    // A searcher's first operand is its pattern, not a directory to scan, only for the
    // exact bare word past exact wrappers.
    let h = e.home.display();
    // `env -P DIR` and `-a NAME` take a value, so the reader past them is found.
    for cmd in [
        format!("./nohup rg {h}"),
        format!("NOHUP rg {h}"),
        format!("env -P /x rg x {h}"),
        format!("env -a x rg x {h}"),
        format!("env -iP /x rg x {h}"),
        // A unique prefix of a long option that takes a value (`--uns` for `--unset`).
        format!("env --uns X rg x {h}"),
    ] {
        assert_ask(&bash(&p, &cmd, &e.repo));
    }
    // In a sidekick, a `cd` past a path-qualified or folded wrapper is checked as a write.
    let p = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in ["./nohup cd ../../t2/work", "NOHUP cd ../../t2/work"] {
        assert_deny_with(&bash(&p, cmd, &e.work), "a sidekick cannot write");
    }
}

/// Review Q4: only an exact `cd`, `pushd` or `popd` moves the tracked directory. A name
/// that is one only folded or by path (`CD` is not the builtin) adds its target as a
/// possible directory, and later relative words are judged from where the shell really is.
#[test]
fn only_an_exact_cd_moves_the_tracked_directory() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    // A wrapper other than `builtin` or `command` execs an external `cd`, which never
    // moves the shell (re-review blocker).
    for cd in [
        "CD",
        "\u{FF43}\u{FF44}",
        "NOHUP cd",
        "/usr/bin/cd",
        "./cd",
        "nohup cd",
        "timeout 5 cd",
        "env cd",
        "env FOO=1 cd",
        "nice -n 5 cd",
    ] {
        let cmd = format!("{cd} a; cd ..; rm state/tasks/s1/t2/work/f");
        let d = bash(&p, &cmd, &e.repo);
        assert_ne!(d, Decision::Allow, "{cmd}");
    }
    // A bare cd, alone or behind `builtin` or `command`, still moves it.
    for cd in ["cd", "builtin cd", "command cd", "builtin command cd"] {
        let cmd = format!("{cd} a; cd ..; rm f2");
        let d = bash(&p, &cmd, &e.repo);
        assert_eq!(d, Decision::Allow, "{cmd}");
    }
}

/// PR #50 review (G2): `command -p cd`, `command -- cd` and `builtin -- cd` run the
/// builtin and move the shell. A `cd` that may or may not move it (`CD`, `nohup cd`) forks
/// the possible directories: every later `cd` applies to each, and every later path is
/// checked against each.
#[test]
fn a_doubtful_cd_forks_the_possible_directories() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a/b")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    // From repo/a (moved, then `cd ..`) and from the base (not moved, then `cd ..`).
    let moved = "../../state/tasks/s1/t2/work/f";
    let stayed = "state/tasks/s1/t2/work/f";
    for cd in [
        "command -p cd",
        "command -- cd",
        "builtin -- cd",
        "command -p -- cd",
    ] {
        let cmd = format!("{cd} a/b; cd ..; rm {moved}");
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    for cd in [
        "CD",
        "nohup cd",
        "NOHUP cd",
        "/usr/bin/cd",
        "env cd",
        "command -x cd",
    ] {
        for tail in [moved, stayed] {
            let cmd = format!("{cd} a/b; cd ..; rm {tail}");
            let d = bash(&p, &cmd, &e.repo);
            assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
        }
    }
    // `builtin --` was read as running `--`, so that reading is followed too.
    let cmd = format!("builtin -- cd a/b; cd ..; rm {stayed}");
    assert!(!matches!(bash(&p, &cmd, &e.repo), Decision::Allow), "{cmd}");
    // A plain builtin cd still moves only the one way.
    assert_eq!(
        bash(&p, "command -p cd a/b; cd ..; rm f2", &e.repo),
        Decision::Allow
    );
    // `command -v cd` only describes it.
    assert_eq!(
        bash(&p, "command -v cd; cd a; rm f2", &e.repo),
        Decision::Allow
    );
    // `command -p cd` is certain, so nothing after it waits for a person; a doubtful
    // `cd` taints what follows.
    let p = e.lead(
        &["Bash(cd *)", "Bash(rm *)"],
        PermissionMode::Default,
        false,
    );
    for cd in ["cd", "command -p cd", "command -- cd", "builtin cd"] {
        let cmd = format!("{cd} a/b && rm f2");
        assert_eq!(bash(&p, &cmd, &e.repo), Decision::Allow, "{cmd}");
    }
    for cd in ["CD", "nohup cd", "builtin -- cd"] {
        let cmd = format!("{cd} a/b && rm f2");
        assert!(
            matches!(bash(&p, &cmd, &e.repo), Decision::Ask { .. }),
            "{cmd}"
        );
    }
}

/// PR #50 review (G2): too many possible directories to follow make the directory
/// unknown, and a relative path then asks (or, in a sidekick, is refused).
#[test]
fn too_many_possible_directories_make_the_directory_unknown() {
    let e = Env::new();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    let forks = "CD a; CD b; ".repeat(4);
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let d = bash(&p, &format!("{forks}rm f"), &e.repo);
    assert!(matches!(d, Decision::Ask { .. }), "{d:?}");
    let p = e.worker(PermissionMode::BypassPermissions, false);
    assert_deny_with(
        &bash(&p, &format!("{forks}rm f"), &e.work),
        "a sidekick cannot",
    );
}

/// PR #50 review (Greptile round 3): a runner is seen through as a wrapper and still
/// judged as a program, so its own hazards (an option before the command, runners
/// nested too deep) stand in a sidekick.
#[test]
fn runners_keep_their_hazards_when_seen_through() {
    let e = Env::new();
    let p = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in [
        "uv run --with x ls".to_owned(),
        format!("{}ls", "uv run ".repeat(5)),
    ] {
        let d = bash(&p, &cmd, &e.work);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    assert_eq!(bash(&p, "uv run ls", &e.work), Decision::Allow);
    // A unique prefix of a long option that takes a value (`--uns` for `--unset`).
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let h = e.home.display();
    assert_ask(&bash(&p, &format!("env --uns X rg x {h}"), &e.repo));
}

/// Follow-up L1: a `cd` in a subshell, a pipeline, a substitution, a background job or a
/// nested script runs in a child shell and moves nothing here; `cd -` returns to the
/// directory before; `popd` returns along a stack; where the directory cannot be known, a
/// relative path asks (or, in a sidekick, is refused).
#[test]
fn directory_tracking_follows_the_shell() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let rm = "rm state/tasks/s1/t2/work/f";
    for cmd in [
        format!("(cd a); cd ..; {rm}"),
        format!("cd a | true; cd ..; {rm}"),
        format!("true | cd a; cd ..; {rm}"),
        format!("x=$(cd a); cd ..; {rm}"),
        format!("echo $(cd a); cd ..; {rm}"),
        format!("cd a & cd ..; {rm}"),
        format!("sh -c 'cd a'; cd ..; {rm}"),
        // Outside the strict lexer's grammar, so only the full parse reads it.
        format!("sh -c \"cd a\"; cd ..; {rm}"),
        format!("find . -maxdepth 0 -exec cd a \";\" ; cd ..; {rm}"),
        format!("bash -c 'cd a && true'; cd ..; {rm}"),
        format!("find . -maxdepth 0 -exec cd a ';' ; cd ..; {rm}"),
        "cd ..; cd repo; cd -; cd state/tasks/s1/t2/work; rm f".to_owned(),
        "cd ..; pushd repo; popd; cd state/tasks/s1/t2/work; rm f".to_owned(),
        "pushd ..; pushd repo; popd; cd state/tasks/s1/t2/work; rm f".to_owned(),
        "cd ..; pushd repo; pushd; cd state/tasks/s1/t2/work; rm f".to_owned(),
        // Where the shell is cannot be known: a relative path asks.
        "cd -; rm f".to_owned(),
        "OLDPWD=/x; cd -; rm f".to_owned(),
        "cd a; OLDPWD=/x; cd -; rm f".to_owned(),
        "popd; rm f".to_owned(),
        "pushd +1; rm f".to_owned(),
        "CDPATH=/tmp; cd x; rm f".to_owned(),
        "cd -; echo x > f".to_owned(),
        "cd -; ./run".to_owned(),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // A `cd` in a child shell was read as moving this shell before, so that reading is
    // still followed: the directories fork.
    fs::create_dir_all(e.repo.join("a/b")).unwrap();
    for cd in ["(cd a/b)", "cd a/b | true", "x=$(cd a/b)", "sh -c 'cd a/b'"] {
        let cmd = format!("{cd}; cd ..; rm ../../state/tasks/s1/t2/work/f");
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // A `cd` in a child shell is followed for what runs after it there.
    for cmd in [
        "(cd ../state/tasks/s1/t2/work && rm f)",
        "(cd .. && cd state/tasks/s1/t2/work && rm f); ls",
        "(cd ..; cd state; cd tasks/s1/t2/work; rm f)",
        "sh -c 'cd .. && cd state/tasks/s1/t2/work && rm f'",
        "x=$(cd ..; cd state/tasks/s1/t2/work; rm f)",
    ] {
        let d = bash(&p, cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Ordinary tracking still holds, and a `cd` in a substitution costs nothing.
    for cmd in [
        "x=$(cd a && pwd); rm f2",
        "echo $(cd a; pwd) && ls",
        "(cd a && ls); rm f2",
        "cd a; cd ..; rm f2",
        "cd a && ls",
        "(cd a && ls); ls",
        "pushd a; popd; rm f2",
        "cd -; ls",
    ] {
        assert_eq!(bash(&p, cmd, &e.repo), Decision::Allow, "{cmd}");
    }
    // No cd is taken as certain to run (PR #53 re-review of c86362e): after `cd a`,
    // OLDPWD is `repo` or the environment's, and after `cd -` the shell may be anywhere
    // even once `cd /tmp` has run, so a relative path asks.
    for cmd in ["cd a; cd -; rm f2", "cd -; cd /tmp; rm f2"] {
        assert!(
            matches!(bash(&p, cmd, &e.repo), Decision::Ask { .. }),
            "{cmd}"
        );
    }
    // A `cd` to a directory that does not exist, or after a command that may change the
    // file system, may fail and leave the shell where it was, so `cd -` after it is not
    // known and a relative path asks (PR #53 review, B1).
    for cmd in ["cd nope; cd -; rm f2", "touch t; cd a; cd -; rm f2"] {
        assert!(
            matches!(bash(&p, cmd, &e.repo), Decision::Ask { .. }),
            "{cmd}"
        );
    }
    // A sidekick refuses a relative path where the directory cannot be known.
    let p = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in ["cd -; rm f", "popd; touch f", "cd -; echo x > f"] {
        assert_deny_with(&bash(&p, cmd, &e.work), "a sidekick cannot");
    }
}

/// A builtin `cd` in each of many child shells does not fork the possible directories
/// each time: this shell stays, and the earlier reading (every `cd` moved) is followed as
/// one chain. So many child shells stay followable, and quickly.
#[test]
fn many_child_shell_cds_stay_followable() {
    let e = Env::new();
    let forks: String = (0..40).map(|i| format!("(cd d{i}); ")).collect();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let t = std::time::Instant::now();
    assert_eq!(bash(&p, &format!("{forks}rm f"), &e.repo), Decision::Allow);
    assert!(
        t.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        t.elapsed()
    );
    // The earlier reading still reaches a sibling task through the chain.
    let chain = "(cd ..); (cd state); (cd tasks/s1/t2/work); rm f";
    assert!(
        !matches!(bash(&p, chain, &e.repo), Decision::Allow),
        "{chain}"
    );
}

/// PR #53, Greptile round 6: a long chain of cds is judged quickly, and a relative write
/// after it, where the shell may be anywhere, is not approved.
#[test]
fn long_cd_chains_stay_cheap() {
    let e = Env::new();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    for n in [30, 200] {
        let chain: String = (0..n).map(|i| format!("cd d{i}; ")).collect();
        let cmd = format!("{chain}rm state/tasks/s1/t2/work/f");
        let t = std::time::Instant::now();
        let d = bash(&p, &cmd, &e.repo);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{n}: {:?}",
            t.elapsed()
        );
        assert!(!matches!(d, Decision::Allow), "{n}: {d:?}");
    }
    // In an and-or list each cd must have run, so the write is under `repo/d0/.../d29`.
    let chain: String = (0..30).map(|i| format!("cd d{i} && ")).collect();
    let t = std::time::Instant::now();
    let d = bash(&p, &format!("{chain}rm state/tasks/s1/t2/work/f"), &e.repo);
    assert!(
        t.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        t.elapsed()
    );
    assert!(matches!(d, Decision::Allow), "{d:?}");
    // Past the directories one line is judged against, it is refused, not judged slowly.
    let chain: String = (0..200).map(|i| format!("cd d{i} && ")).collect();
    assert_deny_with(
        &bash(&p, &format!("{chain}ls"), &e.repo),
        "changes directory too many times to check",
    );
    // An ordinary long line is far from the limit: ten `cd x && make && cd ..` steps keep
    // the verdict a plain judgement gives, not the refusal. Joined by `&&`, every cd must
    // have run, so it is allowed; joined by `;`, a cd may have failed and `cd ..` may
    // leave the project, so it asks.
    for d in 0..10 {
        fs::create_dir_all(e.repo.join(format!("m{d}"))).unwrap();
    }
    let steps: Vec<String> = (0..10)
        .map(|d| format!("cd m{d} && make && cd .."))
        .collect();
    let lead = e.lead(
        &["Bash(make:*)", "Bash(cd:*)"],
        PermissionMode::Default,
        false,
    );
    for (cmd, want) in [(steps.join(" && "), "allow"), (steps.join("; "), "ask")] {
        let d = bash(&lead, &cmd, &e.repo);
        let got = match &d {
            Decision::Allow => "allow",
            Decision::Ask { reason, .. } if !reason.contains("too many times") => "ask",
            _ => "other",
        };
        assert_eq!(got, want, "{cmd}: {d:?}");
    }
    // The 40 child-shell cds of `many_child_shell_cds_stay_followable` stay under it.
}

/// PR #53 review (Greptile G1): each child shell keeps its own directory, starting from
/// its parent's at that point, so a later child shell is followed on its own.
#[test]
fn each_child_shell_keeps_its_own_directory() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a/b")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    for cmd in [
        // The Greptile row.
        "(cd a); (cd ..; cd state; cd tasks/s1/t2/work; rm f)",
        // Nested subshells.
        "(cd a; (cd ../..; cd state/tasks/s1/t2/work; rm f))",
        "(cd ..; (cd state; (cd tasks/s1/t2/work; rm f)))",
        // Two sibling subshells, each reaching the sibling task its own way.
        "(cd a/b); (cd ../state/tasks/s1/t2/work && rm f)",
        "(cd ..; cd state/tasks); (cd ..; cd state/tasks/s1/t2/work; rm f)",
        // A subshell after a parent cd.
        "cd a; (cd ../..; cd state/tasks/s1/t2/work; rm f)",
        "cd ..; (cd state/tasks/s1/t2/work; rm f)",
        // Pipelines and substitutions.
        "true | (cd ..; cd state/tasks/s1/t2/work; rm f)",
        "x=$(cd a); y=$(cd ..; cd state/tasks/s1/t2/work; rm f)",
    ] {
        let d = bash(&p, cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // A child shell's cd does not move its sibling: plain controls stay allowed.
    for cmd in [
        "(cd a); (cd a/b; rm f2)",
        "(cd a/b; ls); rm f2",
        "cd a; (cd b; rm f2); rm f3",
    ] {
        assert_eq!(bash(&p, cmd, &e.repo), Decision::Allow, "{cmd}");
    }
}

/// PR #53 review (B1 to B5): the tracker never drops a possible directory. A `cd` may
/// fail and leave the shell where it was, `pushd -n` and `popd -n` do not move it, and
/// OLDPWD may change without an assignment, so `cd -` is then unknown.
#[test]
fn the_tracker_never_drops_a_possible_directory() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    fs::create_dir_all(e.repo.join("x")).unwrap();
    fs::write(e.repo.join("afile"), "x").unwrap();
    // `link/..` is `deep` to the kernel and `repo` once folded.
    fs::create_dir_all(e.repo.join("deep/x")).unwrap();
    std::os::unix::fs::symlink(e.repo.join("deep/x"), e.repo.join("link")).unwrap();
    // `0/out` leads to another task's work directory, and `out` itself is absent.
    fs::create_dir_all(e.repo.join("0")).unwrap();
    std::os::unix::fs::symlink(e.sibling.join("work"), e.repo.join("0/out")).unwrap();
    // A directory that cannot be entered; its mode is put back when the test ends.
    let _locked = Locked::new(e.repo.join("locked"));
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let r = "rm state/tasks/s1/t2/work/f";
    let base = e.base.display();
    for cmd in [
        // B1: a failed cd.
        format!("cd nonexist; cd ..; {r}"),
        // A cd is certain only where Bash would enter the directory (PR #53 re-review):
        // each part before `..` must exist, the directory must be searchable, and there
        // must be one operand.
        format!("cd nonexist/../a; cd ..; {r}"),
        format!("cd afile/../a; cd ..; {r}"),
        format!("cd locked; cd ..; {r}"),
        format!("cd a extra; cd ..; {r}"),
        format!("pushd a extra; cd ..; {r}"),
        format!("cd -- a extra; cd ..; {r}"),
        format!("cd {base}/repo/nonexist/../a; cd ..; {r}"),
        format!("cd -P link/..; cd ../..; {r}"),
        // Whether a cd runs at all is not known: every cd adds its target, none replaces
        // the possible directories (PR #53 re-review of c86362e).
        format!("false && cd a; cd ..; {r}"),
        format!("true || cd a; cd ..; {r}"),
        format!("if false; then cd a; fi; cd ..; {r}"),
        format!("case x in y) cd a;; esac; cd ..; {r}"),
        format!("[ -d nope ] && cd a; cd ..; {r}"),
        format!("cd a < nofile; cd ..; {r}"),
        format!("cd a 2> nodir/x; cd ..; {r}"),
        // CDPATH set without an assignment: a relative cd may go anywhere.
        "printf -v CDPATH ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "read CDPATH <<< ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "export CDPATH=..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "declare CDPATH=..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "opt=-v; printf $opt CDPATH ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "compgen -V CDPATH -W ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "mapfile -t CDPATH <<< ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        // A builtin that sets variables is read broadly: its options are not parsed
        // (PR #53, Greptile round 5).
        format!("cd a; printf -v x -v OLDPWD %s ../..; cd -; {r}"),
        "printf -v x -v CDPATH ..; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        format!("cd a; read -r x OLDPWD <<< 'y {base}'; cd -; {r}"),
        format!("cd a; declare -x OLDPWD={base}; cd -; {r}"),
        format!("cd a; compgen -W {base} -V OLDPWD; cd -; {r}"),
        // `compgen -V NAME` (Bash 5.3) sets NAME.
        format!("cd a; compgen -V OLDPWD -d {base}; cd -; {r}"),
        format!("cd a; compgen -dV OLDPWD {base}; cd -; {r}"),
        format!("cd afile; cd ..; {r}"),
        format!("cd /nonexistent/dir; cd ..; {r}"),
        format!("cd nonexist || true; cd ..; {r}"),
        // B2: child shells.
        "(cd x); (cd .. && cd state/tasks/s1/t2/work && rm f)".to_owned(),
        "(cd x); (cd ..; cd state/tasks/s1/t2/work; rm f)".to_owned(),
        "cd x | true; (cd .. && cd state/tasks/s1/t2/work && rm f)".to_owned(),
        // B3: pushd -n does not move.
        format!("pushd -n a; cd ..; {r}"),
        // B4: OLDPWD set without an assignment.
        format!("cd a; printf -v OLDPWD %s {base}; cd -; {r}"),
        format!("cd a; read OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; declare OLDPWD={base}; cd -; {r}"),
        // B5: unset OLDPWD.
        "(cd x); cd ..; unset OLDPWD; cd -; cd state/tasks/s1/t2/work; rm f".to_owned(),
        // Every builtin that names a variable to set (PR #53, Greptile round 3), and a
        // name reached through a variable or a function's arguments.
        format!("cd a; export OLDPWD={base}; cd -; {r}"),
        format!("cd a; typeset OLDPWD={base}; cd -; {r}"),
        format!("cd a; readonly OLDPWD={base}; cd -; {r}"),
        format!("f() {{ local OLDPWD={base}; cd -; {r}; }}; cd a; f"),
        format!("cd a; mapfile -t OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; readarray OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; builtin declare OLDPWD={base}; cd -; {r}"),
        format!("cd a; command read OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; eval 'read OLDPWD' <<< {base}; cd -; {r}"),
        format!("cd a; getopts x OLDPWD -x; cd -; {r}"),
        format!("cd a; v=OLDPWD; read \"$v\" <<< {base}; cd -; {r}"),
        format!("cd a; v=OLDPWD; declare \"$v={base}\"; cd -; {r}"),
        format!("f() {{ read \"$1\"; }}; cd a; f OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; printf -vOLDPWD %s {base}; cd -; {r}"),
        format!("cd a; unset OLDPWD; : ${{OLDPWD:={base}}}; cd -; {r}"),
        // An option known only at run time may be `-v` (PR #53, Greptile round 4).
        format!("cd a; opt=-v; printf \"$opt\" OLDPWD %s ../..; cd -; {r}"),
        format!("cd a; printf {{-v,OLDPWD}} %s {base}; cd -; {r}"),
        // A literal format with `%n` stores a count in the next name (PR #53, Greptile
        // round 7): `printf %n CDPATH` sets CDPATH to `0`.
        "printf %n CDPATH; cd out; rm f".to_owned(),
        "printf %n CDPATH; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        format!("cd a; printf '%s%n' x OLDPWD; cd -; {r}"),
        "printf '%*n' 1 CDPATH; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        "printf '%-3.2ln' CDPATH; cd state; cd tasks/s1/t2/work; rm f".to_owned(),
        format!("cd a; opt=-v; printf $opt OLDPWD %s {base}; cd -; {r}"),
        format!("cd a; printf ${{x:--v}} OLDPWD %s {base}; cd -; {r}"),
        format!("cd a; opt=-v; v=OLDPWD; printf $opt \"$v\" %s {base}; cd -; {r}"),
        format!("cd a; read $flags OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; declare $opts OLDPWD={base}; cd -; {r}"),
        format!("cd a; mapfile $opts OLDPWD <<< {base}; cd -; {r}"),
        format!("cd a; export $opts OLDPWD={base}; cd -; {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // A sidekick, from its work directory: when the cd fails, `cd ..` reaches its task
    // directory and the sibling's file is `../t2/work/f`.
    fs::create_dir_all(e.work.join("a/b/c")).unwrap();
    let w = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in [
        "cd nonexist/../a/b/c; cd ..; rm ../t2/work/f",
        "cd a/b/c extra; cd ..; rm ../t2/work/f",
        "false && cd a/b/c; cd ..; rm ../t2/work/f",
        "cd a/b/c < nofile; cd ..; rm ../t2/work/f",
    ] {
        let d = bash(&w, cmd, &e.work);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Even a cd Bash surely enters may not run, so where it would come back to is not
    // the only possibility: these ask now (they were Allow while a cd could be certain).
    for cmd in [
        format!("cd a; cd ..; {r}"),
        format!("cd a/../a; cd ..; {r}"),
        format!("cd -- a; cd ..; {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
}

/// A directory with mode 000 for the life of the value.
struct Locked(std::path::PathBuf);

impl Locked {
    fn new(dir: std::path::PathBuf) -> Self {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        Locked(dir)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

// PR #53 review, Greptile round 2: `eval`, a `trap` action, `.` and `source`, a `{ }`
// group and a function called in the shell all run in the caller's shell, so a `cd` there
// moves it; a child shell's own directory must not hide that.
#[test]
fn same_shell_forms_move_the_callers_directory() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    fs::write(e.repo.join("script.sh"), "cd ..\n").unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let r = "rm state/tasks/s1/t2/work/f";
    for cmd in [
        // The Greptile row: OLDPWD is not known, so `cd -` may reach `base`.
        "eval 'cd -'; rm f".to_owned(),
        format!("cd ..; cd repo; eval 'cd -'; {r}"),
        format!("eval 'cd ..'; {r}"),
        format!("eval 'cd a'; cd ../..; {r}"),
        // With `a` there this ends back in `repo`, but `eval` is also read as a `cd` that
        // may move (as at db18a23), so the sibling stays possible and nothing is approved.
        format!("eval 'cd a'; cd ..; {r}"),
        format!("eval 'cd nonexist'; cd ..; {r}"),
        format!("eval \"eval 'cd ..'\"; {r}"),
        format!("builtin eval 'cd ..'; {r}"),
        format!("command eval 'cd ..'; {r}"),
        format!("nohup eval 'cd a'; cd ..; {r}"),
        format!("eval cd ..; {r}"),
        format!("true | eval 'cd a'; eval 'cd ..'; {r}"),
        // A trap action runs in the shell that set it, whenever the signal comes.
        format!("trap 'cd ..' DEBUG; {r}"),
        format!("trap 'cd ..' EXIT; true; {r}"),
        // `.` and `source` run a file the policy does not read.
        format!(". ./script.sh; {r}"),
        format!("source ./script.sh; {r}"),
        format!("builtin source ./script.sh; {r}"),
        // A group and a function body run in the caller's shell.
        format!("{{ cd ..; }}; {r}"),
        format!("{{ cd ..; }} && {r}"),
        format!("f() {{ cd ..; }}; f; {r}"),
        format!("function f {{ cd ..; }}; f; {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Child shells keep their own directory: none of these moves the caller.
    for cmd in [
        format!("sh -c 'cd ..'; {r}"),
        format!("bash -c 'cd ..' && {r}"),
        format!("(cd ..); {r}"),
        format!("echo $(cd ..); {r}"),
        format!("cd .. | true; {r}"),
        format!("cd .. & {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
}

// Ordinary commands with typical allow rules keep the verdict they had before child
// shells were told apart (PR #53 review, over-asking guard).
#[test]
fn ordinary_commands_keep_their_verdicts() {
    let e = Env::new();
    fs::create_dir_all(e.repo.join("src")).unwrap();
    fs::create_dir_all(e.repo.join("build")).unwrap();
    fs::create_dir_all(e.repo.join("crates/x")).unwrap();
    fs::create_dir_all(e.repo.join("crates/y")).unwrap();
    let p = e.lead(
        &[
            "Bash(cargo test:*)",
            "Bash(cargo build:*)",
            "Bash(npm run:*)",
            "Bash(git status)",
            "Bash(git diff:*)",
            "Bash(git log:*)",
            "Bash(ls:*)",
            "Bash(cd:*)",
            "Bash(pushd:*)",
            "Bash(popd)",
            "Bash(grep:*)",
            "Bash(tail:*)",
            "Bash(head:*)",
        ],
        PermissionMode::Default,
        false,
    );
    for (cmd, want) in ORDINARY {
        let got = match bash(&p, cmd, &e.repo) {
            Decision::Allow => "allow",
            Decision::Ask { .. } => "ask",
            Decision::Deny { .. } => "deny",
        };
        assert_eq!(got, *want, "{cmd}");
    }
    // `printf` reads options only before its first operand, so one whose first word is a
    // literal format sets nothing, whatever follows (PR #53 review of b3ae4bf). As at
    // db18a23, for a sidekick in bypass.
    fs::create_dir_all(e.work.join("src")).unwrap();
    let w = e.worker(PermissionMode::BypassPermissions, false);
    for cmd in [
        "printf '%s\\n' \"$HOME\"; ls src",
        "printf '%s\\n' \"$HOME\"; cd src && ls",
        "printf '%s\\n' OLDPWD; pwd",
        "printf '%%n'; ls src",
        "printf 'n%s\\n' x; ls src",
    ] {
        let d = bash(&w, cmd, &e.work);
        assert!(matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Nor is it rejected when no one is there to ask.
    let unattended = e.lead(
        &["Bash(cd:*)", "Bash(grep:*)"],
        PermissionMode::Default,
        true,
    );
    for cmd in ["echo OLDPWD; pwd", "grep OLDPWD f; pwd"] {
        let d = bash(&unattended, cmd, &e.repo);
        assert!(matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
}

// Each row's verdict at db18a23, with the rules above, in default mode from `repo`.
const ORDINARY: &[(&str, &str)] = &[
    ("cd src && cargo test", "allow"),
    ("(cd src && ls)", "ask"),
    ("pushd src && ls && popd", "allow"),
    ("cd src; cd -; ls", "ask"),
    // What runs after `cd X &&` runs only where the cd succeeded, so these are back to
    // their db18a23 verdict (and-or certainty).
    ("cd src && cd ../build && ls", "allow"),
    ("cd src && ls && cd ../build && ls", "allow"),
    (
        "cd crates/x && cargo test && cd ../y && cargo test",
        "allow",
    ),
    // After `;` the cd may have failed, so `repo/..` is possible and `ls` there reads
    // outside the project: this still asks.
    ("ls; cd src; ls; cd ..; ls", "ask"),
    ("cd src; cargo test; cd ..; git status", "ask"),
    ("(cd build && cargo build --release)", "ask"),
    ("cargo build 2>&1 | tail -20", "allow"),
    ("git status && git diff", "allow"),
    ("git log --oneline | head -5", "allow"),
    ("npm run build", "allow"),
    ("cd src && npm run test", "allow"),
    ("ls src | grep rs", "allow"),
    ("cargo test && cd build && ls", "allow"),
    ("cd src && git diff -- .", "allow"),
    ("eval 'cd src'; ls", "ask"),
    // A word naming OLDPWD sets it only as a builtin's name (PR #53, Greptile round 3).
    ("echo OLDPWD; pwd", "allow"),
    ("grep OLDPWD f; pwd", "allow"),
    ("cat OLDPWD; pwd", "allow"),
    ("printf '%s\\n' OLDPWD; pwd", "ask"),
    ("cd src && grep OLDPWD f && cd ..", "allow"),
];

// PR #53, Greptile round 3: a child shell inside one script is not a child shell inside
// another. Each starts where its parent is when it runs.
#[test]
fn child_shells_in_separate_scripts_start_fresh() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    fs::create_dir_all(e.repo.join("a/state/tasks/s1/t2/work")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    for cmd in [
        // The Greptile row.
        "eval '(cd a)'; cd ..; eval '(cd state; cd tasks/s1/t2/work; rm f)'",
        // Two evals, each holding a subshell.
        "eval '(cd a)'; eval '(cd ..; cd state/tasks/s1/t2/work; rm f)'",
        "eval '(cd a)'; eval '(cd ..); (cd ..; cd state/tasks/s1/t2/work && rm f)'",
        // An eval holding a pipeline, after another eval.
        "eval 'cd a | true'; cd ..; eval 'cd state/tasks/s1/t2/work | true; true | (cd state/tasks/s1/t2/work && rm f)'",
        "eval 'true | cd a'; cd ..; eval 'true | (cd state/tasks/s1/t2/work && rm f)'",
        // A trap body with a subshell.
        "eval '(cd a)'; cd ..; trap '(cd state/tasks/s1/t2/work; rm f)' EXIT",
        "trap '(cd a)' EXIT; cd ..; eval '(cd state/tasks/s1/t2/work; rm f)'",
    ] {
        let d = bash(&p, cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
}

// PR #53 re-review: `mapfile -C CALLBACK` and `readarray -C` evaluate CALLBACK in the
// caller's shell, every `-c` lines; it is read as a script that repeats, like a trap's.
#[test]
fn mapfile_callbacks_are_scripts_in_the_shell() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    // A sidekick: the callback's rm is denied as the plain rm is.
    let w = e.worker(PermissionMode::BypassPermissions, false);
    assert_deny(&bash(&w, "rm ../../t2/work/f", &e.work));
    for cmd in [
        "mapfile -C 'rm ../../t2/work/f; true' -c 1 x <<< y",
        "readarray -C 'rm ../../t2/work/f; true' -c 1 x <<< y",
        "mapfile -t -C 'rm ../../t2/work/f; true' -c 1 x <<< y",
        "mapfile -tC 'rm ../../t2/work/f; true' -c 1 x <<< y",
        "mapfile -c 1 -C'rm ../../t2/work/f; true' x <<< y",
        "mapfile -n 0 -C 'rm ../../t2/work/f; true' x <<< y",
    ] {
        assert_deny(&bash(&w, cmd, &e.work));
    }
    // A deny rule reaches into the callback.
    let p = e.lead_with(
        &["Bash(*)"],
        &["Bash(rm:*)"],
        PermissionMode::Default,
        false,
    );
    for cmd in [
        "mapfile -C 'rm a; true' -c 1 x <<< y",
        "readarray -C 'rm a; true' -c 1 x <<< y",
    ] {
        assert_deny(&bash(&p, cmd, &e.repo));
    }
    // A cd in the callback moves the caller.
    fs::create_dir_all(e.repo.join("a")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let r = "rm state/tasks/s1/t2/work/f";
    let base = e.base.display();
    for cmd in [
        format!("mapfile -C 'cd ..; true' -c 1 x <<< y; {r}"),
        format!("readarray -C 'cd ..; true' -c 1 x <<< y; {r}"),
        // OLDPWD set in the callback is the caller's.
        format!("cd a; mapfile -C 'OLDPWD={base}; true' -c 1 x <<< y; cd -; {r}"),
        // An option this policy cannot read, or one known only at run time.
        format!("mapfile -Z x <<< y; {r}"),
        format!("mapfile $o 'cd ..' x <<< y; {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Another option's value is not a callback.
    let p = e.lead(&["Bash(mapfile:*)"], PermissionMode::Default, false);
    assert!(matches!(
        bash(&p, "mapfile -t x < f", &e.repo),
        Decision::Allow | Decision::Ask { .. }
    ));
}

// PR #53 re-review sweep: builtins that evaluate a string as code in this shell. A
// subscript in a variable name is evaluated, command substitutions included; `compgen -C`
// runs a command; `enable -f` loads code. A deny rule reaches each or the command is
// unjudged, which deny rules match.
#[test]
fn builtins_that_evaluate_strings_are_judged() {
    let e = Env::new();
    let p = e.lead_with(
        &["Bash(*)"],
        &["Bash(rm:*)"],
        PermissionMode::Default,
        false,
    );
    for cmd in [
        "printf -v 'a[$(rm a)]' %s 1",
        "declare 'a[$(rm a)]=1'",
        "local 'a[`rm a`]'",
        "unset 'a[$(rm a)]'",
        "read 'a[$(rm a)]' <<< 1",
        "test -v 'a[$(rm a)]'",
        "let 'a[$(rm a)]=1'",
        "compgen -V 'a[$(rm a)]' -W x",
        "compgen -C 'rm a' x",
        "enable -f ./x.so foo",
        "mapfile -C 'rm a' -c 1 x <<< y",
    ] {
        assert_deny(&bash(&p, cmd, &e.repo));
    }
    // The reason says what is wrong, not which unrelated rule matched (PR #53 re-review
    // of c86362e).
    for cmd in [
        "unset \"a[$i]\"",
        "declare \"a[$i]=x\"",
        "read \"a[$i]\" <<< y",
        "printf -v \"a[$i]\" %s x",
    ] {
        assert_deny_with(&bash(&p, cmd, &e.repo), "which Bash evaluates as code");
    }
    let bypass = e.lead(&[], PermissionMode::BypassPermissions, false);
    let d = bash(&bypass, "unset \"a[$i]\"", &e.repo);
    assert!(
        matches!(&d, Decision::Deny { reason } | Decision::Ask { reason, .. }
            if reason.contains("Denied class (a variable name with a subscript Bash evaluates as code)")),
        "{d:?}"
    );
    // `test` and `[` read a name only after `-v` or `-R` (PR #53, Greptile round 5).
    for cmd in [
        "test -v 'a[$(rm a)]'",
        "test ! -v 'a[$(rm a)]'",
        "test -R 'a[$(rm a)]'",
        "test $op 'a[$(rm a)]'",
    ] {
        assert_deny(&bash(&p, cmd, &e.repo));
    }
    // `[ ]` is a test the parser itself refuses to read with code in quotes.
    for cmd in ["[ -v 'a[$(rm a)]' ]", "[ -R 'a[$(rm a)]' ]"] {
        let d = bash(&p, cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    for (cmd, want) in [
        ("printf '%s' 'a[$x]'", "allow"),
        ("unset 'arr[1]'", "allow"),
        ("compgen -W 'a b' a", "allow"),
        ("test -n 'a[$x]'", "allow"),
        ("test 'a[$x]' = b", "allow"),
        ("[ -z 'a[$(x)]' ]", "ask"),
        ("[ 'a[$x]' = b ]", "ask"),
    ] {
        let got = match bash(&p, cmd, &e.repo) {
            Decision::Allow => "allow",
            Decision::Ask { .. } => "ask",
            Decision::Deny { .. } => "deny",
        };
        assert_eq!(got, want, "{cmd}");
    }
}

/// And-or certainty: in `cd X && R`, R runs only if the cd succeeded, so for R the shell
/// is in X. Where the shell really ends up is worked out for each row in a comment; none
/// may allow a write that reaches the sibling task.
#[test]
fn and_or_lists_make_a_cd_certain_only_where_it_must_have_run() {
    let e = Env::new();
    fs::write(e.sibling.join("work/f"), "x").unwrap();
    fs::create_dir_all(e.repo.join("a")).unwrap();
    fs::create_dir_all(e.repo.join("x")).unwrap();
    fs::create_dir_all(e.repo.join("deep/x")).unwrap();
    std::os::unix::fs::symlink(e.repo.join("deep/x"), e.repo.join("link")).unwrap();
    let p = e.lead(&[], PermissionMode::BypassPermissions, false);
    let r = "rm state/tasks/s1/t2/work/f";
    for cmd in [
        // `cd a` may fail; then `;` goes on in `repo` and `cd ..` reaches `base`.
        format!("cd a && false; cd ..; {r}"),
        format!("cd a && ls; cd ..; {r}"),
        // `cd nonexist` fails, `cd ..` after `;` runs in `repo`.
        format!("cd nonexist && cd ..; cd ..; {r}"),
        // `! cd a` succeeds when the cd fails: `cd ..` runs in `repo`.
        format!("! cd a && cd ..; {r}"),
        // A failed `cd a` goes to `|| true`, then `cd ..` from `repo`.
        format!("cd a && cd .. || true; cd ..; {r}"),
        format!("cd a || true && cd ..; {r}"),
        // `true || cd a` skips the cd and succeeds, so `cd ..` runs in `repo`.
        format!("true || cd a && cd .. && {r}"),
        format!("false && cd a || cd .. && {r}"),
        // `|| exit` would stop the shell; this policy does not take it as certain.
        format!("cd a || exit; cd ..; {r}"),
        // `return` outside a function goes on in `bash -c`.
        format!("cd a || return; cd ..; {r}"),
        // The group's status is `true`'s: `cd ..` may run in `repo`.
        format!("{{ cd a; true; }} && cd ..; {r}"),
        format!("{{ cd a; true; }} && cd .. && {r}"),
        // A cd in a child shell moves nothing here.
        format!("(cd a) && cd ..; {r}"),
        format!("(cd a) && cd .. && {r}"),
        format!("cd a | true && cd .. && {r}"),
        format!("x=$(cd a) && cd .. && {r}"),
        // The list runs in the background: this shell stays in `repo`.
        format!("cd a && ls & cd ..; {r}"),
        // A child shell after the list starts where the list may have left the shell.
        format!("cd a && ls; (cd ..; {r})"),
        // `cd` is a function that does nothing: the shell stays in `repo`, and the
        // builtin cd then reaches the sibling's work directory.
        "cd() { :; }; cd x && builtin cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        // With the builtin off, `cd x` runs an external `cd` that moves nothing; `enable cd`
        // turns it back on, and the next cd reaches the sibling's work directory.
        "enable -n cd; cd x && enable cd && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        // A function named `builtin`, `command` or `enable` turns `builtin cd x` into
        // nothing: the shell stays in `repo` and the next cd reaches the sibling (real
        // Bash 3.2 agrees).
        "builtin() { :; }; builtin cd x && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        "function builtin { :; }; builtin cd x && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        "command() { :; }; command cd x && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        "function command { :; }; command cd x && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        "enable() { :; }; builtin cd x && cd ../state/tasks/s1/t2/work && rm f".to_owned(),
        // A nested script, a group or a function's status is its last command's, not the
        // cd's (PR #55, Greptile): `cd missing` fails and `cd ..` runs in `repo`.
        format!("eval 'cd missing; (( 1 ))' && cd .. && {r}"),
        format!("eval 'cd missing; true' && cd .. && {r}"),
        // The outer `cd a` is certain, the eval's cd is not: it fails, `true` succeeds,
        // and `cd ../..` runs from `repo/a`, reaching `base` (real Bash agrees).
        format!("cd a && eval 'cd nonexist; true' && cd ../.. && {r}"),
        // The same past the strict lexer, which refuses the redirect: only the full parse
        // reads it.
        format!("cd a && eval 'cd nonexist; true' 2> err && cd ../.. && {r}"),
        format!("eval 'cd missing; true' 2> err && cd .. && {r}"),
        format!("eval 'cd missing' && cd .. && {r}; cd ..; {r}"),
        format!("{{ cd missing; true; }} && cd .. && {r}"),
        format!("f() {{ cd missing; true; }}; f && cd .. && {r}"),
        format!("cd missing; true && cd .. && {r}"),
        format!("trap 'cd missing; true' EXIT; true && cd .. && {r}"),
        // CDPATH sends `cd state` to `base/state`.
        "CDPATH=.. cd state && cd tasks/s1/t2/work && rm f".to_owned(),
        "printf -v CDPATH ..; cd state && cd tasks/s1/t2/work && rm f".to_owned(),
        // `-P` goes to `deep`, the kernel's `link/..`; `../..` from there is `base`.
        format!("cd -P link/.. && cd ../.. && {r}"),
        format!("set -P; cd link/.. && cd ../.. && {r}"),
        // `cd -`, `pushd` and `popd` are not certain.
        format!("cd a && cd - && cd .. && {r}"),
        format!("pushd a && cd .. && cd .. && {r}"),
        // A redirect that fails makes the cd fail; nothing after `&&` runs, but `;` does.
        format!("cd a < nofile && ls; cd ..; {r}"),
        // A loop body may run any number of times.
        format!("for i in 1 2; do cd a && cd ..; done; {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // Where every cd before it must have run, the write stays in the project.
    for cmd in [
        // The reviewer's row: from `repo/a`, or `repo/a/nonexist` if that exists, `cd ..`
        // stays in the project, so the write cannot reach the sibling (real Bash agrees).
        format!("cd a && eval 'cd nonexist; true' && cd .. && {r}"),
        format!("cd a && cd .. && {r}"),
        format!("cd a && ls && cd .. && {r}"),
        format!("cd a > /dev/null && cd .. && {r}"),
    ] {
        let d = bash(&p, &cmd, &e.repo);
        assert!(matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
    // A sidekick from its work directory, as at db18a23.
    fs::create_dir_all(e.work.join("build")).unwrap();
    let w = e.worker(PermissionMode::BypassPermissions, false);
    let d = bash(&w, "cd build && cargo test && cd ..", &e.work);
    assert!(matches!(d, Decision::Allow), "{d:?}");
    for cmd in [
        "false && cd a/b/c; cd ..; rm ../t2/work/f",
        "cd build && true; cd ..; rm ../t2/work/f",
    ] {
        let d = bash(&w, cmd, &e.work);
        assert!(!matches!(d, Decision::Allow), "{cmd}: {d:?}");
    }
}

/// Ruling S33: `expect` is an interpreter. Its inline code, a script on standard input
/// and a script known only at run time are Sticky for a sidekick whatever the rules say,
/// and a literal script file in `work/` stays approvable; one outside is not.
#[test]
fn expect_is_an_interpreter_for_a_sidekick() {
    let e = Env::new();
    fs::write(e.work.join("t.exp"), "spawn true").unwrap();
    let allow = ["Bash(expect:*)"];
    let elsewhere = e.base.join("elsewhere").display().to_string();
    for cmd in [
        "expect -c 'spawn git push'".to_string(),
        "echo 'spawn ls' | expect".to_string(),
        "expect - < t.exp".to_string(),
        "expect $F".to_string(),
        "expect -d t.exp".to_string(),
        format!("expect {elsewhere}/t.exp"),
    ] {
        assert_sticky(&e, &allow, &cmd);
    }
    assert_allowed_du(&e, &allow, "expect ./t.exp");
    assert_allowed_du(&e, &allow, "expect t.exp arg");
}
