//! `fusor land list`, `apply` and `revert` (Task 22): landings addressed as
//! `<session-tag>/L<n>` across this repo's sessions, made by real `fusor -p` runs against the
//! mock endpoint, then listed, applied and reverted from outside their sessions.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Env, Reply, body, end_turn, tool_call, usage};
use serde_json::{Value, json};

const LEAD: &str = "claude-opus-5-5";
const SIDEKICK: &str = "claude-haiku-5-5";
const CHECK: &str = "sh check.sh";

fn cheap() -> common::TurnUsage {
    usage(10, 0, 0, 5)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Stdout, stderr and every lead journal, for a failed assertion.
fn trace(env: &Env, out: &Output) -> String {
    let j: Vec<String> = lead_dirs(env)
        .iter()
        .flat_map(|d| {
            fs::read_to_string(d.join("journal.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let mut t = serde_json::from_str::<Value>(l).unwrap()["entry"].to_string();
                    t.truncate(400);
                    t
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let errors: Vec<String> = env
        .requests()
        .iter()
        .map(body)
        .flat_map(|r| r["messages"].as_array().cloned().unwrap_or_default())
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == "tool_result" && b["is_error"] == true)
        .map(|b| b["content"].to_string())
        .collect();
    format!(
        "stdout:\n{}\nstderr:\n{}\njournal:\n{}\ntool errors:\n{}",
        stdout(out),
        stderr(out),
        j.join("\n"),
        errors.join("\n")
    )
}

fn brief(files: &[&str], acceptance: &[&str]) -> Value {
    json!({
        "kind": "edit",
        "goal": "make the change",
        "files": files,
        "constraints": [],
        "acceptance": acceptance.iter().map(|c| json!({"command": c, "timeout_s": 60})).collect::<Vec<_>>(),
        "may_edit_tests": false,
        "capabilities": {},
        "budget": {"usd_cents": 100, "wall_clock_s": 600},
        "hints": [],
    })
}

fn call(id: &str, name: &str, input: Value) -> Reply {
    tool_call(id, name, input, cheap()).into()
}

fn end(text: &str) -> Reply {
    end_turn(text, cheap()).into()
}

/// The lead plans one step, delegates `b` on it, waits, accepts t1, runs `then`, and ends.
fn lead_delegates(b: &Value, then: Vec<Reply>) -> Vec<Reply> {
    let mut s = vec![
        call("p1", "Plan", json!({"action": "add", "text": "the change"})),
        call(
            "d1",
            "Delegate",
            json!({"action": "start", "step": "s1", "brief": b}),
        ),
        end("waiting"),
        call(
            "a1",
            "TaskReview",
            json!({"action": "accept", "task": "t1"}),
        ),
    ];
    s.extend(then);
    s.push(end("done"));
    s
}

/// A sidekick that reads then writes each `(path, content)`, runs each Bash command, then
/// reports Done.
fn sidekick(files: &[(&str, &str)], bash: &[&str]) -> Vec<Reply> {
    let mut s = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        s.push(call(&format!("r{i}"), "Read", json!({ "file_path": p })));
        s.push(call(
            &format!("w{i}"),
            "Write",
            json!({"file_path": p, "content": c}),
        ));
    }
    for (i, b) in bash.iter().enumerate() {
        s.push(call(&format!("b{i}"), "Bash", json!({ "command": b })));
    }
    s.push(call(
        "rep",
        "Report",
        json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": "done"}),
    ));
    s
}

/// `fusor -p` with `--land <land>`, trusted, JSON output, plus `extra`.
fn run(env: &Env, land: &str, extra: &[&str]) -> Output {
    env.fusor()
        .args([
            "-p",
            "fix a.txt please",
            "--land",
            land,
            "--trust",
            "--output-format",
            "json",
        ])
        .args(extra)
        .output()
        .unwrap()
}

/// `fusor land <args>`.
fn land(env: &Env, args: &[&str]) -> Output {
    env.fusor().arg("land").args(args).output().unwrap()
}

/// `fusor land list --json`, which must succeed.
fn list_json(env: &Env) -> Value {
    let out = land(env, &["list", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(env, &out));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", stdout(&out)))
}

/// The listed landing at `addr`.
fn listed<'a>(v: &'a Value, addr: &str) -> &'a Value {
    v["landings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["address"] == addr)
        .unwrap_or_else(|| panic!("no {addr} in {v:#}"))
}

/// The lead sessions' directories, oldest first.
fn lead_dirs(env: &Env) -> Vec<PathBuf> {
    env.metas()
        .into_iter()
        .filter(|(_, m)| m["parent"].is_null())
        .map(|(d, _)| d)
        .collect()
}

/// A session directory's tag: the last 12 hex characters of its id (Ruling 75).
fn tag_of(dir: &Path) -> String {
    let id = dir.file_name().unwrap().to_str().unwrap().replace('-', "");
    id[id.len() - 12..].to_owned()
}

/// A session's journal entries.
fn journal_of(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join("journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["entry"].clone())
        .collect()
}

fn user_file(env: &Env, p: &str) -> Option<String> {
    fs::read_to_string(env.repo_path().join(p)).ok()
}

/// A repo whose `a.txt` says "broken" and whose `check.sh` passes once it says "fixed".
fn fix_repo() -> Env {
    let env = Env::git(&[("a.txt", "broken\n"), ("check.sh", "grep -q fixed a.txt\n")]);
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env
}

/// Scripts one `-p` run: the lead delegates the fix of `a.txt`, the sidekick makes it.
fn script_fix(env: &Env) {
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK]), vec![])),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
}

/// A `--land hold` run of the fix, which leaves its Final held as L1 and exits 7.
fn held_run(env: &Env) -> Output {
    script_fix(env);
    let out = run(env, "hold", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(env, &out));
    assert_eq!(user_file(env, "a.txt").as_deref(), Some("broken\n"));
    out
}

/// The same live files in a plain folder or staged on an unborn branch.
fn before_history(unborn: bool) -> Env {
    let env = fix_repo();
    fs::remove_dir_all(env.repo_path().join(".git")).unwrap();
    if unborn {
        env.git_cmd(&["init", "-q", "-b", "main"]);
        env.git_cmd(&["add", "a.txt"]);
    }
    env
}

#[test]
fn saved_landing_uses_its_own_history_and_never_touches_the_index() {
    for unborn in [false, true] {
        let env = before_history(unborn);
        let index = env.repo_path().join(".git/index");
        let staged = fs::read(&index).ok();
        script_fix(&env);
        let out = env
            .fusor()
            .args(["-p", "fix a.txt", "--trust"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
        assert!(stderr(&out).contains("--land in-place"));
        assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
        let tag = tag_of(&env.lead_dir());
        let addr = format!("{tag}/L1");
        assert_eq!(listed(&list_json(&env), &addr)["state"], "held");
        let requests = env.requests().len();
        for command in [&["reconcile"][..], &["apply", &addr]] {
            let out = land(&env, command);
            assert!(out.status.success(), "{}", trace(&env, &out));
        }
        assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
        let out = land(&env, &["revert", &addr]);
        assert!(out.status.success(), "{}", trace(&env, &out));
        assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
        assert_eq!(listed(&list_json(&env), &addr)["state"], "reverted");
        assert_eq!(fs::read(&index).ok(), staged);
        assert_eq!(env.repo_path().join(".git").exists(), unborn);
        assert_eq!(env.requests().len(), requests);
    }
}

#[test]
fn saved_diff_survives_a_changed_root_or_history_without_permitting_writes() {
    for change in [
        "replace",
        "init",
        "first commit",
        "switch branch",
        "damaged",
    ] {
        let env = before_history(matches!(change, "first commit" | "switch branch"));
        held_run(&env);
        let addr = format!("{}/L1", tag_of(&env.lead_dir()));
        let root = env.repo_path();
        match change {
            "replace" => {
                fs::rename(&root, env.home.path().join("old")).unwrap();
                fs::create_dir(&root).unwrap();
                fs::write(root.join("a.txt"), "broken\n").unwrap();
            }
            "init" => {
                env.git_cmd(&["init", "-q"]);
            }
            "first commit" => {
                env.git_cmd(&["commit", "-qm", "first"]);
            }
            "switch branch" => {
                env.git_cmd(&["symbolic-ref", "HEAD", "refs/heads/next"]);
            }
            _ => {
                fs::create_dir(root.join(".git")).unwrap();
            }
        }
        let journal = env.lead_dir().join("journal.jsonl");
        let before = fs::read(&journal).unwrap();
        assert_eq!(listed(&list_json(&env), &addr)["state"], "held");
        let out = land(&env, &["diff", &addr]);
        assert!(out.status.success(), "{}", trace(&env, &out));
        assert!(stdout(&out).contains("-broken\n+fixed\n"), "{out:?}");
        for action in ["apply", "revert"] {
            let out = land(&env, &[action, &addr]);
            assert!(!out.status.success(), "{}", trace(&env, &out));
            assert!(stderr(&out).contains("fusor land diff"), "{out:?}");
        }
        assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
        assert_eq!(fs::read(&journal).unwrap(), before, "{change}");
    }
}

#[test]
fn saved_diff_respects_exclusions_added_after_the_hold() {
    let env = before_history(false);
    held_run(&env);
    let root = env.repo_path();
    for rule in [".fusorignore", ".gitignore"] {
        fs::write(root.join(rule), "a.txt\n").unwrap();
        let out = land(&env, &["diff", "L1"]);
        assert!(!out.status.success(), "{rule}: {out:?}");
        assert!(stdout(&out).is_empty());
        assert!(!stderr(&out).contains("a.txt"));
        fs::remove_file(root.join(rule)).unwrap();
    }
}

#[test]
fn in_place_data_edit_checks_headings_and_row_values_in_each_kind_of_folder() {
    for history in ["plain", "unborn", "committed"] {
        let env = if history == "committed" {
            fix_repo()
        } else {
            before_history(history == "unborn")
        };
        let root = env.repo_path();
        fs::write(root.join("notes.csv"), "item,qty\ntea,3\n").unwrap();
        fs::write(
            root.join("check.sh"),
            "printf 'item,count\\ntea,3\\n' | cmp - notes.csv\n",
        )
        .unwrap();
        env.script(vec![
            (
                LEAD,
                lead_delegates(&brief(&["notes.csv"], &[CHECK]), vec![]),
            ),
            (
                SIDEKICK,
                sidekick(&[("notes.csv", "item,count\ntea,3\n")], &[]),
            ),
        ]);
        let out = run(&env, "in-place", &[]);
        assert!(out.status.success(), "{}", trace(&env, &out));
        assert_eq!(
            user_file(&env, "notes.csv").as_deref(),
            Some("item,count\ntea,3\n")
        );
        let addr = format!("{}/L1", tag_of(&env.lead_dir()));
        let diff = land(&env, &["diff", &addr]);
        assert!(diff.status.success(), "{}", trace(&env, &diff));
        assert!(
            stdout(&diff).contains("-item,qty\n+item,count\n tea,3"),
            "{diff:?}"
        );
        let redacted = env
            .fusor()
            .env("EXAMPLE_TOKEN", "item,count")
            .args(["land", "diff", &addr])
            .output()
            .unwrap();
        assert!(redacted.status.success(), "{redacted:?}");
        assert!(!stdout(&redacted).contains("item,count"));
        assert!(stdout(&redacted).contains("[redacted: EXAMPLE_TOKEN]"));
        assert_eq!(root.join(".git").exists(), history != "plain");
    }
}

/// Two sessions made back to back, each with its Final held as L1. Returns their tags,
/// oldest first.
fn two_held_sessions() -> (Env, String, String) {
    let env = fix_repo();
    held_run(&env);
    // Each run's script is mounted afresh, so the second run starts from its first reply.
    env.rt.block_on(env.mock.reset());
    held_run(&env);
    let dirs = lead_dirs(&env);
    assert_eq!(dirs.len(), 2, "{dirs:?}");
    (env, tag_of(&dirs[0]), tag_of(&dirs[1]))
}

/// Nine numbered lines, `first` in place of line 1.
fn lines(first: &str) -> String {
    let mut s = format!("{first}\n");
    for n in 2..=9 {
        s.push_str(&format!("{n}\n"));
    }
    s
}

/// Runs git against the harness repo; returns trimmed stdout.
fn harness_git(env: &Env, args: &[&str]) -> String {
    let repos = env.fusor_dir().join("repos");
    let harness = fs::read_dir(&repos)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "git"))
        .expect("a harness repo");
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", env.home.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--git-dir")
        .arg(&harness)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// No file in the user's tree, `.git` included, holds a conflict marker.
fn no_conflict_markers(root: &Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = fs::read(&p) {
                let t = String::from_utf8_lossy(&bytes);
                assert!(
                    !t.contains("<<<<<<<") && !t.contains(">>>>>>>") && !t.contains("|||||||"),
                    "{}: {t}",
                    p.display()
                );
            }
        }
    }
}

// ---- the Done-when path: a conflicting -p landing reverted with one command ----

#[test]
fn p_landing_conflict_exits_needs_you_and_reverts_with_one_command() {
    let base = lines("1");
    let env = Env::git(&[("a.txt", &base), ("check.sh", "grep -q one a.txt\n")]);
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    // t1 edits line 1; once it is accepted, the lead edits line 1 itself, in place.
    env.script(vec![
        (
            LEAD,
            lead_delegates(
                &brief(&["a.txt"], &[CHECK]),
                vec![
                    call("lr", "Read", json!({"file_path": "a.txt"})),
                    call(
                        "le",
                        "Edit",
                        json!({"file_path": "a.txt", "old_string": "1\n2\n", "new_string": "LEAD\n2\n"}),
                    ),
                ],
            ),
        ),
        (SIDEKICK, sidekick(&[("a.txt", &lines("one"))], &[])),
    ]);
    let out = run(&env, "in-place", &["--permission-mode", "acceptEdits"]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    // The lead's line stands, and nothing anywhere holds a conflict marker.
    assert_eq!(user_file(&env, "a.txt"), Some(lines("LEAD")));
    no_conflict_markers(&env.repo_path());
    let dirs = lead_dirs(&env);
    assert_eq!(dirs.len(), 1);
    let (lead, tag) = (&dirs[0], tag_of(&dirs[0]));
    let session = lead.file_name().unwrap().to_str().unwrap().to_owned();
    let j = journal_of(lead);
    // The end-of-run sync conflicted and was skipped (Ruling 86).
    assert!(
        j.iter()
            .any(|e| e["type"] == "sync_skipped" && e["paths"] == json!(["a.txt"])),
        "{}",
        trace(&env, &out)
    );
    let addr = format!("{tag}/L1");
    let v = list_json(&env);
    let l1 = listed(&v, &addr);
    assert_eq!(l1["state"], "held", "{v:#}");
    assert_eq!(l1["reason"], "tree_moved", "{v:#}");
    assert_eq!(l1["paths"], json!(["a.txt"]), "{v:#}");
    assert_eq!(l1["kind"], "final", "{v:#}");

    // One command, with no argument (Ruling 60).
    let out = land(&env, &["revert"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(stdout(&out).contains(&addr), "{}", trace(&env, &out));
    // The superseding commit's tree has a.txt at base; the user's tree keeps the lead's line.
    let tip = format!("refs/fusor/integration/{session}");
    assert_eq!(
        harness_git(&env, &["show", &format!("{tip}:a.txt")]),
        base.trim_end()
    );
    assert_eq!(user_file(&env, "a.txt"), Some(lines("LEAD")));
    // Ruling 31's order: a Supersede for each step of the Final, then LandingReverted.
    let j = journal_of(lead);
    let supersede = j
        .iter()
        .position(|e| e["type"] == "plan" && e["entry"]["op"] == "supersede")
        .unwrap_or_else(|| panic!("no supersede: {j:#?}"));
    assert_eq!(j[supersede]["entry"]["step"], "s1", "{j:#?}");
    let supersedes = j
        .iter()
        .filter(|e| e["type"] == "plan" && e["entry"]["op"] == "supersede")
        .count();
    assert_eq!(supersedes, 1, "{j:#?}");
    let reverted = j
        .iter()
        .position(|e| e["type"] == "landing_reverted" && e["landing"] == "L1")
        .unwrap_or_else(|| panic!("no landing_reverted: {j:#?}"));
    assert!(supersede < reverted, "{j:#?}");
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "reverted", "{v:#}");
}

// ---- apply ----

#[test]
fn a_checkout_hold_can_be_applied_after_switching_back() {
    let env = fix_repo();
    held_run(&env);
    let addr = format!("{}/L1", tag_of(&env.lead_dir()));
    let original = env.git_cmd(&["branch", "--show-current"]);
    env.git_cmd(&["checkout", "-qb", "other"]);
    let out = land(&env, &["apply", &addr]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("Switch back"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("fresh session"));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    env.git_cmd(&["checkout", "-q", &original]);
    let out = land(&env, &["apply", &addr]);
    assert!(out.status.success(), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
}

#[test]
fn land_apply_lands_a_held_final() {
    let env = fix_repo();
    let run_out = held_run(&env);
    let tag = tag_of(&lead_dirs(&env)[0]);
    let addr = format!("{tag}/L1");
    // The run's own note names the command, with the address this command takes.
    assert!(
        stderr(&run_out).contains(&format!("apply with fusor land apply {addr}")),
        "{}",
        stderr(&run_out)
    );
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "held", "{v:#}");
    assert_eq!(listed(&v, &addr)["reason"], "requested", "{v:#}");
    let out = land(&env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    // What it approves is printed before it acts: the approval comes before the landing.
    let text = stdout(&out);
    let approval = text
        .find("approves:")
        .unwrap_or_else(|| panic!("{}", trace(&env, &out)));
    let landed = text
        .find(&format!("landed {addr}"))
        .unwrap_or_else(|| panic!("{}", trace(&env, &out)));
    assert!(approval < landed, "{text}");
    assert!(text[approval..landed].contains("--land hold"), "{text}");
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "landed", "{v:#}");
    // A second apply is refused, and changes nothing.
    let out = land(&env, &["apply", &addr]);
    assert_ne!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(
        stderr(&out).contains("landed already"),
        "{}",
        trace(&env, &out)
    );
}

// ---- a live session ----

#[test]
fn land_revert_refuses_a_live_session() {
    let env = fix_repo();
    held_run(&env);
    let lead = lead_dirs(&env).remove(0);
    let addr = format!("{}/L1", tag_of(&lead));
    let before = fs::read_to_string(lead.join("journal.jsonl")).unwrap();
    // The session is live while its lock is held, as its own process holds it.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lead.join("live.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    for args in [
        vec!["revert", addr.as_str()],
        vec!["revert"],
        vec!["apply", &addr],
    ] {
        let out = land(&env, &args);
        assert_eq!(
            out.status.code(),
            Some(6),
            "{args:?}: {}",
            trace(&env, &out)
        );
        assert!(
            stderr(&out).contains("resolve it in the running session"),
            "{args:?}: {}",
            trace(&env, &out)
        );
    }
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    assert_eq!(
        fs::read_to_string(lead.join("journal.jsonl")).unwrap(),
        before
    );
    // Listing reads the journal only, so a live session still lists.
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "held", "{v:#}");
    drop(lock);
}

// ---- addresses ----

#[test]
fn ambiguous_landing_id_lists_candidates() {
    let (env, a, b) = two_held_sessions();
    let out = land(&env, &["apply", "L1"]);
    assert_eq!(out.status.code(), Some(2), "{}", trace(&env, &out));
    let e = stderr(&out);
    assert!(e.contains(&format!("{a}/L1")), "{e}");
    assert!(e.contains(&format!("{b}/L1")), "{e}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let v = list_json(&env);
    assert_eq!(listed(&v, &format!("{a}/L1"))["state"], "held");
    assert_eq!(listed(&v, &format!("{b}/L1"))["state"], "held");
}

/// Two sessions made back to back, seconds apart (two scripted runs cannot share the mock
/// at once). Tags of ids made in the same millisecond are pinned by fusor-store's
/// `tags_of_ids_made_in_the_same_millisecond_differ`.
#[test]
fn sessions_made_back_to_back_have_distinct_tags_and_apply_acts_on_one() {
    let (env, a, b) = two_held_sessions();
    assert_ne!(a, b);
    // The text listing names both, each with its own address.
    let out = land(&env, &["list"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let text = stdout(&out);
    assert!(text.contains(&format!("{a}/L1")), "{text}");
    assert!(text.contains(&format!("{b}/L1")), "{text}");
    // Applying one acts on that session only.
    let out = land(&env, &["apply", &format!("{b}/L1")]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    let v = list_json(&env);
    assert_eq!(listed(&v, &format!("{a}/L1"))["state"], "held", "{v:#}");
    assert_eq!(listed(&v, &format!("{b}/L1"))["state"], "landed", "{v:#}");
    let dirs = lead_dirs(&env);
    assert!(
        !journal_of(&dirs[0])
            .iter()
            .any(|e| e["type"] == "landing_approved"),
        "the other session was written to"
    );
}

#[test]
fn land_revert_without_id_refuses_when_several_sessions_have_landings() {
    let (env, a, b) = two_held_sessions();
    let out = land(&env, &["revert"]);
    assert_eq!(out.status.code(), Some(2), "{}", trace(&env, &out));
    let e = stderr(&out);
    assert!(e.contains(&format!("{a}/L1")), "{e}");
    assert!(e.contains(&format!("{b}/L1")), "{e}");
    for d in lead_dirs(&env) {
        assert!(
            !journal_of(&d)
                .iter()
                .any(|e| e["type"] == "landing_reverted" || e["type"] == "landing_intent"),
            "{}",
            trace(&env, &out)
        );
    }
}

// ---- list runs no reconcile ----

/// A process the test started, killed when dropped.
struct Proc(Child);

impl Proc {
    fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn land_list_kills_nothing() {
    // An unattended run parks t1 for its hook change, keeping its task directory.
    let env = Env::git(&[
        ("check.sh", "grep -q changed .githooks/pre-commit\n"),
        ("edit-hook.sh", "echo '# changed' >> .githooks/pre-commit\n"),
        (".githooks/pre-commit", "#!/bin/sh\n"),
    ]);
    env.git_cmd(&["config", "core.hooksPath", ".githooks"]);
    env.permissions(&[&format!("Bash({CHECK})"), "Bash(sh edit-hook.sh)"], &[]);
    env.script(vec![
        (
            LEAD,
            lead_delegates(&brief(&[".githooks/pre-commit"], &[CHECK]), vec![]),
        ),
        (SIDEKICK, sidekick(&[], &["sh edit-hook.sh"])),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let lead = lead_dirs(&env).remove(0);
    let session = lead.file_name().unwrap().to_str().unwrap().to_owned();
    let task_dir = env.tasks_dir().join(&session).join("t1");
    assert!(task_dir.join("mark").exists(), "{}", trace(&env, &out));
    // A process working in the kept directory, holding the task's marker: reconcile's to kill.
    let mut p = Proc(
        Command::new("sleep")
            .arg("60")
            .current_dir(task_dir.join("work"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .stdin(Stdio::from(fs::File::open(task_dir.join("mark")).unwrap()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let before = fs::read_to_string(lead.join("journal.jsonl")).unwrap();
    let out = land(&env, &["list"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let out = land(&env, &["list", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(p.alive(), "fusor land list killed a process");
    assert_eq!(
        fs::read_to_string(lead.join("journal.jsonl")).unwrap(),
        before,
        "fusor land list wrote to the journal"
    );
    // The command that does reconcile kills it: the process was one reconcile would kill.
    let out = land(&env, &["revert"]);
    let end = Instant::now() + Duration::from_secs(30);
    while p.alive() {
        assert!(
            Instant::now() < end,
            "reconcile left it: {}",
            trace(&env, &out)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- an unreadable session (review m1) ----

#[test]
fn a_bare_address_is_refused_while_a_session_cannot_be_read() {
    let (env, a, _) = two_held_sessions();
    // The newer session's journal now says a newer Fusor wrote it, so it cannot be read.
    let newer = lead_dirs(&env).remove(1);
    let path = newer.join("journal.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let last = lines.last_mut().unwrap();
    let mut v: Value = serde_json::from_str(last).unwrap();
    v["schema"] = json!(99);
    *last = v.to_string();
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let name = newer.file_name().unwrap().to_str().unwrap().to_owned();
    // A bare L1 and a bare revert would otherwise resolve to the readable session alone.
    for args in [vec!["apply", "L1"], vec!["revert", "L1"], vec!["revert"]] {
        let out = land(&env, &args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            trace(&env, &out)
        );
        let e = stderr(&out);
        assert!(e.contains(&name), "{args:?}: {e}");
        assert!(e.contains("<tag>/L<n>"), "{args:?}: {e}");
    }
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    // A tagged address still works.
    let out = land(&env, &["apply", &format!("{a}/L1")]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
}

// ---- a run that ended without its Final (final review M1) ----

/// A `-p` run whose final gates fail: `check.sh` passes for t1's change alone, and fails once
/// the lead's own edit reaches the tip. It ends with t1 merged and no landing recording it.
/// Returns the session's tag and the run's output.
fn gates_failed_run(env: &Env) -> (String, Output) {
    env.permissions(&[&format!("Bash({CHECK})"), "Edit(broken.txt)"], &[]);
    env.script(vec![
        (
            LEAD,
            lead_delegates(
                &brief(&["a.txt"], &[CHECK]),
                vec![call(
                    "w1",
                    "Write",
                    json!({"file_path": "broken.txt", "content": "x\n"}),
                )],
            ),
        ),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(env, &out));
    assert_eq!(user_file(env, "a.txt").as_deref(), Some("broken\n"));
    (tag_of(&lead_dirs(env)[0]), out)
}

fn gates_failed_repo() -> Env {
    Env::git(&[
        ("a.txt", "broken\n"),
        ("check.sh", "grep -q fixed a.txt && test ! -e broken.txt\n"),
    ])
}

#[test]
fn a_merge_its_run_did_not_land_is_listed_and_applied_only_once_listed() {
    let env = gates_failed_repo();
    let (tag, run_out) = gates_failed_run(&env);
    let addr = format!("{tag}/L1");
    // The run names the next step.
    let e = stderr(&run_out);
    assert!(e.contains("`fusor land list`"), "{e}");
    assert!(e.contains("`fusor land reconcile`"), "{e}");
    // The listing shows the merge, without an address, with why its run did not land it.
    let out = land(&env, &["list"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let text = stdout(&out);
    assert!(text.contains("merge of t1"), "{text}");
    assert!(text.contains("pending"), "{text}");
    assert!(text.contains("final gates failed"), "{text}");
    assert!(text.contains("`fusor land reconcile`"), "{text}");
    assert!(!text.contains(&addr), "{text}");
    let v = list_json(&env);
    assert_eq!(v["landings"], json!([]), "{v:#}");
    assert_eq!(v["pending"][0]["task"], "t1", "{v:#}");
    assert_eq!(v["pending"][0]["tag"], tag.as_str(), "{v:#}");
    assert_eq!(v["pending"][0]["not_landed"], "final_gates_failed", "{v:#}");
    // An address never listed: its reconcile records it, and it is shown, not applied.
    let out = land(&env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let e = stderr(&out);
    assert!(e.contains(&format!("{addr}  merge of t1  held")), "{e}");
    assert!(e.contains("run this command again"), "{e}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "held", "{v:#}");
    assert_eq!(listed(&v, &addr)["reason"], "reconciled", "{v:#}");
    assert_eq!(v["pending"], json!([]), "{v:#}");
    // Now listed, it applies, and what it approves names the final-gate failure.
    let out = land(&env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let text = stdout(&out);
    let approval = text.find("approves:").unwrap_or_else(|| panic!("{text}"));
    assert!(text[approval..].contains("final gates failed"), "{text}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
}

#[test]
fn a_bare_revert_refuses_a_landing_its_own_reconcile_made() {
    let env = gates_failed_repo();
    let (tag, _) = gates_failed_run(&env);
    let addr = format!("{tag}/L1");
    let out = land(&env, &["revert"]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let e = stderr(&out);
    assert!(e.contains(&addr), "{e}");
    assert!(e.contains("run this command again"), "{e}");
    let lead = lead_dirs(&env).remove(0);
    assert!(
        !journal_of(&lead)
            .iter()
            .any(|e| e["type"] == "landing_reverted" || e["type"] == "landing_intent"),
        "{}",
        trace(&env, &out)
    );
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "held", "{v:#}");
    // A second run acts on it.
    let out = land(&env, &["revert"]);
    assert_ne!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let v = list_json(&env);
    assert_eq!(listed(&v, &addr)["state"], "reverted", "{v:#}");
}

#[test]
fn land_reconcile_records_what_a_run_left_and_acts_on_nothing() {
    let env = gates_failed_repo();
    let (tag, _) = gates_failed_run(&env);
    let addr = format!("{tag}/L1");
    let out = land(&env, &["reconcile"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    // It prints the listing, with the landing it recorded.
    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "{addr}  merge of t1  held (finished by reconcile)"
        )),
        "{text}"
    );
    assert!(text.contains("final gates failed"), "{text}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let lead = lead_dirs(&env).remove(0);
    assert!(
        !journal_of(&lead)
            .iter()
            .any(|e| e["type"] == "landed" || e["type"] == "landing_intent"),
        "{}",
        trace(&env, &out)
    );
    // A second reconcile has nothing to do, and the landing, listed now, applies at once.
    let out = land(&env, &["reconcile"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let out = land(&env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
}

#[test]
fn land_reconcile_leaves_a_live_session_alone_and_exits_0() {
    // A running session is normal, not a refusal of anything asked (final-fixes review m1):
    // the others are settled, the live one is named on stderr, and the exit is 0.
    let env = gates_failed_repo();
    gates_failed_run(&env);
    let lead = lead_dirs(&env).remove(0);
    let before = fs::read_to_string(lead.join("journal.jsonl")).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lead.join("live.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let out = land(&env, &["reconcile"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(
        stderr(&out).contains("another Fusor process is using"),
        "{}",
        trace(&env, &out)
    );
    assert_eq!(
        fs::read_to_string(lead.join("journal.jsonl")).unwrap(),
        before
    );
    drop(lock);
}

#[test]
fn land_reconcile_exits_1_when_reconcile_fails() {
    // A session whose journal cannot be read is a reconcile error: exit 1, named.
    let env = gates_failed_repo();
    gates_failed_run(&env);
    let lead = lead_dirs(&env).remove(0);
    let path = lead.join("journal.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let last = lines.last_mut().unwrap();
    let mut v: Value = serde_json::from_str(last).unwrap();
    v["schema"] = json!(99);
    *last = v.to_string();
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let out = land(&env, &["reconcile"]);
    assert_eq!(out.status.code(), Some(1), "{}", trace(&env, &out));
    let name = lead.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(stderr(&out).contains(&name), "{}", trace(&env, &out));
}

// ---- the other endings without a Final (final-fixes review m3) ----

/// A fix repo whose check, in its third run over the fixed file, runs `then`: the task's
/// own gate and the merge gate are the first two, so the third is the final gates'.
fn fix_repo_running_in_the_final_gates(then: impl FnOnce(&Env) -> String) -> Env {
    let env = Env::git(&[("a.txt", "broken\n")]);
    let then = then(&env);
    let check = format!(
        "if grep -q fixed a.txt; then\n\
         \x20 n=$(( $(cat '{c}' 2>/dev/null || echo 0) + 1 )); echo $n > '{c}'\n\
         \x20 if [ $n -ge 3 ]; then\n{then}\n\x20 fi\n\
         fi\n\
         grep -q fixed a.txt\n",
        c = env.markers.path().join("fixed-runs").display(),
    );
    fs::write(env.repo_path().join("check.sh"), check).unwrap();
    env.git_cmd(&["add", "-A"]);
    env.git_cmd(&["commit", "-q", "-m", "check"]);
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    script_fix(&env);
    env
}

/// `fusor -p` as [`run`] starts it, without waiting.
fn spawn_run(env: &Env) -> Child {
    env.fusor_std()
        .args([
            "-p",
            "fix a.txt please",
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// Starts the run, waits until its final gates run (the check touches `started`), and
/// sends `signal`; returns the run's output.
fn signalled_in_the_final_gates(signal: &str) -> (Env, Output) {
    let started = tempfile::tempdir().unwrap();
    let marker = started.path().join("started");
    let env =
        fix_repo_running_in_the_final_gates(|_| format!("touch '{}'; sleep 50", marker.display()));
    let child = spawn_run(&env);
    let end = Instant::now() + Duration::from_secs(90);
    while !marker.exists() {
        assert!(Instant::now() < end, "the final gates never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let out = child.wait_with_output().unwrap();
    (env, out)
}

/// The run left t1 merged with no landing: the listing names it with `state`, as a
/// pending row with `not_landed`; the first apply records and shows it (exit 7), naming
/// `approves` the second time, which lands it.
fn pending_then_applied_on_the_second_try(
    env: &Env,
    state: &str,
    not_landed: Value,
    approves: &str,
) {
    let tag = tag_of(&lead_dirs(env)[0]);
    let addr = format!("{tag}/L1");
    let out = land(env, &["list"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(env, &out));
    let text = stdout(&out);
    assert!(
        text.contains(&format!("{tag}  merge of t1  {state}")),
        "{}",
        trace(env, &out)
    );
    let v = list_json(env);
    assert_eq!(v["pending"][0]["task"], "t1", "{v:#}");
    assert_eq!(v["pending"][0]["not_landed"], not_landed, "{v:#}");
    let out = land(env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(env, &out));
    assert!(
        stderr(&out).contains("run this command again"),
        "{}",
        trace(env, &out)
    );
    assert_eq!(user_file(env, "a.txt").as_deref(), Some("broken\n"));
    let out = land(env, &["apply", &addr]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(env, &out));
    let text = stdout(&out);
    let approval = text.find("approves:").unwrap_or_else(|| panic!("{text}"));
    assert!(text[approval..].contains(approves), "{text}");
    assert_eq!(user_file(env, "a.txt").as_deref(), Some("fixed\n"));
}

#[test]
fn an_interrupted_run_lists_its_merge_and_applies_it_once_listed() {
    let (env, out) = signalled_in_the_final_gates("-INT");
    assert_eq!(out.status.code(), Some(130), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    pending_then_applied_on_the_second_try(
        &env,
        "pending: not landed by its run, because the run was interrupted",
        json!("interrupted"),
        "the run was interrupted",
    );
}

#[test]
fn a_crashed_run_lists_its_merge_and_applies_it_once_listed() {
    // A kill leaves no stop record, so the journal gives no reason.
    let (env, out) = signalled_in_the_final_gates("-KILL");
    assert_ne!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    pending_then_applied_on_the_second_try(
        &env,
        "pending: merged, and no landing records it yet",
        Value::Null,
        "a merge its run ended without landing",
    );
}

#[test]
fn a_refused_final_lists_its_merge_and_applies_it_once_listed() {
    // The final gates' check puts a commit on the integration branch that nothing explains,
    // so the Final is refused. The harness repo lives under the Fusor directory.
    let env = fix_repo_running_in_the_final_gates(|env| {
        format!(
            "H=$(ls -d '{}'/repos/*.git | head -1)\n\
             R=$(git --git-dir=\"$H\" for-each-ref --format='%(refname)' refs/fusor/integration/)\n\
             T=$(git --git-dir=\"$H\" rev-parse \"$R\")\n\
             C=$(git --git-dir=\"$H\" -c user.name=t -c user.email=t@example.com \
             commit-tree \"$T^{{tree}}\" -p \"$T\" -m stray)\n\
             git --git-dir=\"$H\" update-ref \"$R\" \"$C\" \"$T\"",
            env.fusor_dir().display()
        )
    });
    let out = spawn_run(&env).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let err = stderr(&out);
    assert!(err.contains("the final landing was refused"), "{err}");
    assert!(!err.contains("fusor: landed "), "{err}");
    assert!(!err.contains("fusor: holding "), "{err}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let left = &v["fusor"]["outcome"]["left"];
    assert!(left["final_refused"].is_string(), "{v:#}");
    assert_eq!(left["pending"][0]["not_landed"], "final_refused", "{v:#}");
    assert_eq!(v["fusor"]["landed"], json!([]));
    assert_eq!(v["fusor"]["held"], json!([]));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    // The refused Final is listed too.
    let text = stdout(&land(&env, &["list"]));
    assert!(text.contains("final of t1  refused"), "{text}");
    pending_then_applied_on_the_second_try(
        &env,
        "pending: not landed by its run, because its Final landing was refused",
        json!("final_refused"),
        "its Final landing was refused",
    );
}

#[test]
fn moving_the_original_folder_keeps_its_diff_available_for_inspection_only() {
    let env = before_history(false);
    held_run(&env);
    let addr = format!("{}/L1", tag_of(&env.lead_dir()));
    let journal = env.lead_dir().join("journal.jsonl");
    let before = fs::read(&journal).unwrap();
    let moved = env.home.path().join("renamed");
    fs::rename(env.repo_path(), &moved).unwrap();
    let in_folder = |args: &[&str]| {
        env.fusor()
            .current_dir(&moved)
            .arg("land")
            .args(args)
            .output()
            .unwrap()
    };
    let list = in_folder(&["list", "--json"]);
    let listing: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(listed(&listing, &addr)["state"], "held");
    let diff = in_folder(&["diff", &addr]);
    assert!(stdout(&diff).contains("-broken\n+fixed\n"), "{diff:?}");
    for command in ["apply", "revert"] {
        let out = in_folder(&[command, &addr]);
        assert!(!out.status.success(), "{out:?}");
        assert!(stderr(&out).contains("fusor land diff"), "{out:?}");
    }
    assert_eq!(fs::read(moved.join("a.txt")).unwrap(), b"broken\n");
    assert_eq!(fs::read(journal).unwrap(), before);
}
