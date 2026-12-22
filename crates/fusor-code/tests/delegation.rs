//! `fusor -p` with delegation: the lead's tools, the merge queue and the end-of-run landing,
//! the fallbacks to M0's path, `--approve-exec-config`, limits and signals. The mock answers
//! the lead and the sidekick each from its own script, matched on the request's `model`.

mod common;
#[path = "fixtures/key_runs.rs"]
mod key_runs;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::str::FromStr;
use std::time::{Duration, Instant};

use common::{
    Env, Reply, body, delayed, end_turn, events, openai_patch_call, openai_tool_call, openai_usage,
    openrouter_end_turn, openrouter_tool_call, openrouter_usage, read_log, tool_call, usage,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const LEAD: &str = "claude-opus-5-5";
const SIDEKICK: &str = "claude-haiku-5-5";
const PROMPT: &str = "fix a.txt please (prompt-marker-7f3a)";
const CHECK: &str = "sh check.sh";

fn json_out(out: &[u8]) -> Value {
    serde_json::from_slice(out).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(out)))
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Stderr and the lead journal's moves, results and reports, for a failed assertion.
fn trace(env: &Env, out: &Output) -> String {
    let j: Vec<String> = env
        .metas()
        .into_iter()
        .filter(|(_, m)| m["parent"].is_null())
        .flat_map(|(d, _)| {
            fs::read_to_string(d.join("journal.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let e = &serde_json::from_str::<Value>(l).unwrap()["entry"];
                    let mut t = e.to_string();
                    t.truncate(400);
                    t
                })
                .collect::<Vec<_>>()
        })
        .collect();
    // The tool errors, which explain most gate failures.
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
        "{}\njournal:\n{}\ntool errors:\n{}",
        stderr(out),
        j.join("\n"),
        errors.join("\n")
    )
}

fn cheap() -> common::TurnUsage {
    usage(10, 0, 0, 5)
}

/// An Edit brief over `files`, accepted by `acceptance`.
fn brief(files: &[&str], acceptance: &[&str], may_edit_tests: bool) -> Value {
    json!({
        "kind": "edit",
        "goal": "make the change",
        "files": files,
        "constraints": [],
        "acceptance": acceptance.iter().map(|c| json!({"command": c, "timeout_s": 60})).collect::<Vec<_>>(),
        "may_edit_tests": may_edit_tests,
        "capabilities": {},
        "budget": {"usd_cents": 100, "wall_clock_s": 600},
        "hints": [],
    })
}

fn plan_add(id: &str, text: &str) -> Reply {
    tool_call(id, "Plan", json!({"action": "add", "text": text}), cheap()).into()
}

fn delegate(id: &str, step: &str, b: &Value) -> Reply {
    tool_call(
        id,
        "Delegate",
        json!({"action": "start", "step": step, "brief": b}),
        cheap(),
    )
    .into()
}

fn accept(id: &str, task: &str) -> Reply {
    tool_call(
        id,
        "TaskReview",
        json!({"action": "accept", "task": task}),
        cheap(),
    )
    .into()
}

fn end(text: &str) -> Reply {
    end_turn(text, cheap()).into()
}

/// The lead plans one step, delegates `b` on it, waits, accepts t1 and ends.
fn lead_delegates(b: &Value) -> Vec<Reply> {
    vec![
        plan_add("p1", "the change"),
        delegate("d1", "s1", b),
        end("waiting"),
        accept("a1", "t1"),
        end("done"),
    ]
}

/// A sidekick that reads and then writes each `(path, content)` (a file the repo has must be
/// read before it is written; reading a new one is a harmless tool error), runs each Bash
/// command, then reports Done.
fn sidekick(files: &[(&str, &str)], bash: &[&str]) -> Vec<Reply> {
    let mut s: Vec<Reply> = Vec::new();
    for (i, (p, c)) in files.iter().enumerate() {
        s.push(tool_call(&format!("r{i}"), "Read", json!({ "file_path": p }), cheap()).into());
        s.push(
            tool_call(
                &format!("w{i}"),
                "Write",
                json!({"file_path": p, "content": c}),
                cheap(),
            )
            .into(),
        );
    }
    for (i, b) in bash.iter().enumerate() {
        s.push(tool_call(&format!("b{i}"), "Bash", json!({ "command": b }), cheap()).into());
    }
    s.push(
        tool_call(
            "rep",
            "Report",
            json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": "done"}),
            cheap(),
        )
        .into(),
    );
    s
}

/// A repo whose `a.txt` says "broken" and whose `check.sh` passes once it says "fixed".
fn fix_repo() -> Env {
    Env::git(&[("a.txt", "broken\n"), ("check.sh", "grep -q fixed a.txt\n")])
}

/// `fusor -p PROMPT --land <land> --trust --output-format json` plus `extra`.
fn run(env: &Env, land: &str, extra: &[&str]) -> Output {
    env.fusor()
        .args([
            "-p",
            PROMPT,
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

/// [`run`] with `OPENAI_API_KEY` set too.
fn run_with_openai(env: &Env, land: &str, extra: &[&str]) -> Output {
    env.fusor()
        .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
        .args([
            "-p",
            PROMPT,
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

/// The lead's journal entries.
fn journal(env: &Env) -> Vec<Value> {
    let path = env.lead_dir().join("journal.jsonl");
    fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["entry"].clone())
        .collect()
}

fn entries<'a>(j: &'a [Value], kind: &str) -> Vec<&'a Value> {
    j.iter().filter(|e| e["type"] == kind).collect()
}

fn user_file(env: &Env, p: &str) -> Option<String> {
    fs::read_to_string(env.repo_path().join(p)).ok()
}

fn decimal(v: &Value) -> Decimal {
    Decimal::from_str(v.as_str().unwrap_or_else(|| panic!("{v}"))).unwrap()
}

/// The sum of every `model_turn`'s cost in the session at `dir`.
fn logged_cost(dir: &Path) -> Decimal {
    events(&read_log(dir), "model_turn")
        .iter()
        .map(|t| decimal(&t["cost_usd"]))
        .sum()
}

fn tool_names(req: &Value) -> Vec<String> {
    req["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

fn solo_lead_tools() -> Vec<String> {
    fusor_tools::ToolRegistry::m0_default()
        .specs()
        .into_iter()
        .map(|s| s.name)
        .chain(["Skill".to_string()])
        .collect()
}

fn system_texts(req: &Value) -> Vec<String> {
    req["system"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["text"].as_str().unwrap().to_owned())
        .collect()
}

fn m0_system() -> Vec<String> {
    fusor_agent::system_prompt(&[])
        .into_iter()
        .map(|b| b.text)
        .collect()
}

/// Every tool result the lead got back, as `(tool_use_id, is_error, text)`.
fn tool_results(env: &Env) -> Vec<(String, bool, String)> {
    let mut out = Vec::new();
    for r in env.requests_for(LEAD) {
        for m in r["messages"].as_array().unwrap() {
            for b in m["content"].as_array().into_iter().flatten() {
                if b["type"] == "tool_result" {
                    let item = (
                        b["tool_use_id"].as_str().unwrap().to_owned(),
                        b["is_error"].as_bool().unwrap_or(false),
                        b["content"].to_string(),
                    );
                    if !out.contains(&item) {
                        out.push(item);
                    }
                }
            }
        }
    }
    out
}

fn moves_to<'a>(j: &'a [Value], task: u32, to: &str) -> Vec<&'a Value> {
    entries(j, "task_moved")
        .into_iter()
        .filter(|e| e["task"] == format!("t{task}") && e["to"] == to)
        .collect()
}

// ---- the happy path and --land ----

#[test]
fn a_headless_run_reports_no_landings_when_nothing_is_delegated() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "hold", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["delegation"], "on", "{v:#}");
    assert_eq!(v["fusor"]["landed"], json!([]));
    assert_eq!(v["fusor"]["held"], json!([]));
}

#[test]
fn a_headless_run_reports_what_landed_in_place() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (
            LEAD,
            lead_delegates(&brief(&["a.txt", "b.txt"], &[CHECK], false)),
        ),
        (
            SIDEKICK,
            sidekick(&[("a.txt", "fixed\n"), ("b.txt", "new\n")], &[]),
        ),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "b.txt").as_deref(), Some("new\n"));
    assert_eq!(
        line_starting(&stderr(&out), "fusor: landed "),
        "fusor: landed L1 in place: 2 files"
    );
    let v = json_out(&out.stdout);
    let id: fusor_store::SessionId = v["session_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        v["fusor"]["landed"],
        json!([{
            "landing": "L1", "address": format!("{}/L1", id.tag()), "files": 2
        }])
    );
    assert_eq!(v["fusor"]["held"], json!([]));
}

#[test]
fn a_headless_run_reports_what_it_holds() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "hold", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    let id: fusor_store::SessionId = v["session_id"].as_str().unwrap().parse().unwrap();
    let address = format!("{}/L1", id.tag());
    let err = stderr(&out);
    assert_eq!(
        line_starting(&err, "fusor: holding "),
        format!("fusor: holding L1; apply with fusor land apply {address}")
    );
    assert_eq!(err.matches(&address).count(), 1, "{err}");
    assert_eq!(
        v["fusor"]["held"],
        json!([{"landing": "L1", "address": address}])
    );
    assert_eq!(v["fusor"]["landed"], json!([]));
}

#[test]
fn the_headless_delegation_prompt_explains_only_the_selected_mode_and_stays_stable() {
    for (mode, explanation, other) in [
        (
            "in-place",
            "Fusor will write merged work into the working tree when the run ends, \
             after final gates pass, unless Fusor reports a hold.",
            "hold",
        ),
        (
            "hold",
            "Fusor will hold merged work for `fusor land apply` after final gates pass.",
            "in-place",
        ),
    ] {
        let env = fix_repo();
        env.script(vec![(LEAD, vec![plan_add("p1", "look"), end("done")])]);
        let out = run(&env, mode, &[]);
        assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
        let requests = env.requests_for(LEAD);
        assert!(requests.len() >= 2);
        let delegation = &system_texts(&requests[0])[1];
        assert!(delegation.contains(&format!("Selected mode: `--land {mode}`")));
        assert!(delegation.contains(explanation));
        assert!(!delegation.contains(&format!("--land {other}")));
        for r in &requests[1..] {
            assert_eq!(r["system"], requests[0]["system"]);
        }
    }
}

#[test]
fn p_delegates_merges_and_lands_in_place() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["delegation"], "on", "{v:#}");
    assert_eq!(v["fusor"]["approve_exec_config"], false);
    assert_eq!(
        line_starting(&stderr(&out), "fusor: landed "),
        "fusor: landed L1 in place: 1 file"
    );
    let j = journal(&env);
    assert_eq!(entries(&j, "merged").len(), 1, "{j:#?}");
    assert_eq!(entries(&j, "landed").len(), 1, "{j:#?}");
    // A normal end never cancels the lead's token, which would be an interrupt (Ruling 64).
    assert!(entries(&j, "supervisor_stopped").is_empty(), "{j:#?}");
    assert!(entries(&j, "cancelled").is_empty(), "{j:#?}");
    assert!(moves_to(&j, 1, "cancelled").is_empty(), "{j:#?}");
    // The lead had the delegation tools and the delegation system block.
    let first = &env.requests_for(LEAD)[0];
    let names = tool_names(first);
    for t in ["Plan", "Delegate", "TaskReview", "ReadDiff", "Landing"] {
        assert!(names.iter().any(|n| n == t), "{names:?}");
    }
    assert_eq!(system_texts(first).len(), m0_system().len() + 1);
    // The sidekick worked in its own session, a child of the lead.
    assert_eq!(env.child_dirs().len(), 1);
}

#[test]
fn p_land_bogus_lists_both_modes() {
    let env = fix_repo();
    let out = run(&env, "bogus", &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let e = stderr(&out);
    assert!(e.contains("in-place") && e.contains("hold"), "{e}");
    assert!(env.requests().is_empty());
}

#[test]
fn p_land_hold_lands_nothing_and_exits_needs_you() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "hold", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let j = journal(&env);
    let finals: Vec<&Value> = entries(&j, "landing_queued")
        .into_iter()
        .filter(|e| e["kind"].get("final").is_some())
        .collect();
    assert_eq!(finals.len(), 1, "{j:#?}");
    let held = entries(&j, "landing_held");
    assert_eq!(held.len(), 1, "{j:#?}");
    assert_eq!(held[0]["landing"], finals[0]["landing"]);
    assert_eq!(held[0]["reason"], "requested", "{j:#?}");
    assert!(entries(&j, "landed").is_empty());
    assert!(stderr(&out).contains("fusor land"), "{}", trace(&env, &out));
    // The result says what needs you: the held Final, with its address (final review m4).
    let v = json_out(&out.stdout);
    let o = &v["fusor"]["outcome"];
    assert_eq!(o["needs_you"], true, "{v:#}");
    let tag = env
        .lead_dir()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .replace('-', "");
    let tag = &tag[tag.len() - 12..];
    let l = &o["left"]["landings"][0];
    assert_eq!(
        l["address"],
        format!("{tag}/{}", finals[0]["landing"].as_str().unwrap())
    );
    assert_eq!(l["kind"], "final", "{v:#}");
    assert_eq!(l["state"], "held", "{v:#}");
    assert_eq!(l["reason"], "requested", "{v:#}");
    assert_eq!(o["left"]["final_gates_failed"], false, "{v:#}");
}

// ---- delegation off ----

#[test]
fn p_no_delegate_sends_solo_lead_tools_only() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "in-place", &["--no-delegate"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let reqs = env.requests_for(LEAD);
    assert_eq!(reqs.len(), 1);
    assert_eq!(tool_names(&reqs[0]), solo_lead_tools());
    assert_eq!(system_texts(&reqs[0]), m0_system());
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["delegation"], "off: --no-delegate", "{v:#}");
    assert_eq!(v["fusor"]["landed"], json!([]));
    assert_eq!(v["fusor"]["held"], json!([]));
    assert!(
        !stderr(&out).contains("delegation off"),
        "{}",
        trace(&env, &out)
    );
    // No supervisor ran: the lead's journal is empty.
    assert!(journal(&env).is_empty());
}

#[test]
fn p_no_delegate_ignores_an_unpriced_sidekick_model() {
    // PR #57 G1: a lead-only run never uses the sidekick model, so it is neither resolved
    // nor priced. With delegation enabled the missing price is explained once.
    let env = fix_repo();
    env.write_fusor_settings(json!({"sidekick": {"model": "claude-unpriced-9"}}));
    env.script(vec![(LEAD, vec![end("hello"), end("hello")])]);
    let out = run(&env, "in-place", &["--no-delegate"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(!stderr(&out).contains("no price"));
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert!(stderr(&out).contains("sidekick model"), "{}", stderr(&out));
    assert_eq!(stderr(&out).matches("the lead works alone").count(), 1);
    assert_eq!(env.requests_for(LEAD).len(), 2);
    assert!(env.requests_for(SIDEKICK).is_empty());
}

const OUTSIDE_GIT: &str =
    "fusor: This folder has no Git history. Fusor will keep its own outside the folder for edits.";
const GIT_UNAVAILABLE: &str =
    "fusor: Git is unavailable. Your sidekick can scout and the lead can make edits.";
const SCOUT_AND_EDIT: &str =
    "fusor: Your sidekick scouts in this folder. Edits use a private copy.";

fn count_lines(stderr: &str, prefix: &str) -> usize {
    stderr.lines().filter(|l| l.starts_with(prefix)).count()
}

fn outside_git() -> Env {
    let env = Env::new();
    // The empty .git in Env::new would look like a damaged repository.
    fs::remove_dir(env.repo_path().join(".git")).unwrap();
    env
}

#[test]
fn unborn_repository_reports_the_actual_solo_choice() {
    let env = outside_git();
    env.git_cmd(&["init", "-q"]);
    env.script(vec![(LEAD, vec![end("ok")])]);
    let out = run(&env, "hold", &["--sidekick-model", "none"]);
    assert!(out.status.success(), "{}", trace(&env, &out));
    assert_eq!(
        json_out(&out.stdout)["fusor"]["delegation"],
        "off: --sidekick-model none"
    );
}

fn scouting_only(env: &Env, out: &Output, line: &str) {
    let e = stderr(out);
    assert!(out.status.success(), "{}", trace(env, out));
    assert_eq!(count_lines(&e, line), 1, "{e}");
    assert!(!e.contains("delegation off:"), "{e}");
    assert!(!e.contains("preparing a private copy"), "{e}");
    assert_eq!(json_out(&out.stdout)["fusor"]["delegation"], "on");
    let req = &env.requests_for(LEAD)[0];
    assert_eq!(req["cache_control"]["ttl"], "1h");
    assert!(tool_names(req).contains(&"Delegate".into()));
    assert!(!env.fusor_dir().join("repos").exists());
    assert!(!env.fusor_dir().join("folders").exists());
    let j = journal(env);
    assert_eq!(entries(&j, "scout_init").len(), 1);
    assert!(entries(&j, "session_init").is_empty());
    assert!(entries(&j, "snapshot").is_empty());
}

#[test]
fn p_scouts_without_a_landing_choice_or_a_copy_with_and_without_git_history() {
    for history in ["none", "unborn", "commit"] {
        let env = if history == "commit" {
            fix_repo()
        } else {
            outside_git()
        };
        if history == "unborn" {
            env.git_cmd(&["init", "-q"]);
        }
        fs::write(env.repo_path().join("live.txt"), "shipment on Tuesday\n").unwrap();
        let mut query = brief(&["live.txt"], &[], false);
        query["kind"] = json!("query");
        query["goal"] = json!("When is shipment?");
        let report = json!({
            "claimed_status":"done", "open_questions":[], "notes":"date found",
            "findings":[
                {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"shipment on Tuesday"},
                {"path":"t1a1e1","start_line":1,"end_line":1,"quote":"never sent"}
            ]
        });
        env.script(vec![
            (
                LEAD,
                vec![
                    plan_add("p", "Read dates"),
                    delegate("d", "s1", &query),
                    end("waiting"),
                    end("Tuesday"),
                ],
            ),
            (
                SIDEKICK,
                vec![
                    tool_call("r", "Read", json!({"file_path":"live.txt"}), cheap()).into(),
                    tool_call("rep", "Report", report, cheap()).into(),
                ],
            ),
        ]);
        let tasks = env.home.path().join("missing/tasks");
        let out = env
            .fusor()
            .env("FUSOR_TASKS_DIR", &tasks)
            .env("FUSOR_TEST_MIN_FREE_BYTES", u64::MAX.to_string())
            .args(["-p", "Check shipment", "--trust", "--output-format", "json"])
            .output()
            .unwrap();
        scouting_only(
            &env,
            &out,
            if history == "commit" {
                SCOUT_AND_EDIT
            } else {
                OUTSIDE_GIT
            },
        );
        assert!(!tasks.exists());
        let request = &env.requests_for(SIDEKICK)[0];
        let tools = tool_names(request);
        for allowed in ["Read", "Grep", "Glob", "Bash", "ReadStored", "Report"] {
            assert!(tools.iter().any(|t| t == allowed), "{tools:?}");
        }
        assert_eq!(tools.len(), 6);
        let messages = env.requests_for(LEAD).last().unwrap()["messages"].to_string();
        assert!(
            messages.contains("shipment on Tuesday") && !messages.contains("never sent"),
            "{messages}"
        );
        let err = stderr(&out);
        for expected in [
            "Scout · t1",
            "When is shipment?",
            "live.txt",
            "Checked",
            "shipment on Tuesday",
            "dropped",
        ] {
            assert!(err.contains(expected), "{expected}: {err}");
        }
        assert!(!err.contains("never sent"));
        let v = json_out(&out.stdout);
        assert_eq!(v["fusor"]["held"], json!([]));
        assert_eq!(v["fusor"]["landed"], json!([]));
        let side_cost = logged_cost(&env.child_dirs()[0]);
        assert!(side_cost > Decimal::ZERO);
        let stats = env
            .fusor()
            .args(["stats", "last", "--json"])
            .output()
            .unwrap();
        let stats = json_out(&stats.stdout);
        assert_eq!(stats["delegation_share"], 1.0);
        assert_eq!(decimal(&stats["sidekick_usd"]), side_cost);
        assert_eq!(decimal(&stats["wasted_spend_usd"]), Decimal::ZERO);
    }
}

#[test]
fn a_failed_private_snapshot_does_not_block_the_next_live_question() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    fs::File::create(env.repo_path().join(".gitattributes"))
        .unwrap()
        .set_len((1 << 20) + 1)
        .unwrap();
    let mut query = brief(&["a.txt"], &[], false);
    query["kind"] = json!("query");
    query["goal"] = json!("What is the current text?");
    env.script(vec![
        (
            LEAD,
            vec![
                plan_add("p", "Check then fix a.txt"),
                delegate("edit", "s1", &brief(&["a.txt"], &[CHECK], false)),
                delegate("live", "s1", &query),
                end("waiting"),
                end("broken"),
            ],
        ),
        (
            SIDEKICK,
            vec![
                tool_call("r", "Read", json!({"file_path":"a.txt"}), cheap()).into(),
                tool_call(
                    "rep",
                    "Report",
                    json!({
                        "claimed_status":"done","open_questions":[], "notes":"live only",
                        "findings":[{"path":"t1a1e1","start_line":1,"end_line":1,"quote":"broken"}]
                    }),
                    cheap(),
                )
                .into(),
            ],
        ),
    ]);
    let out = run(&env, "hold", &[]);
    assert!(out.status.success(), "{}", trace(&env, &out));
    assert!(
        tool_results(&env)
            .iter()
            .any(|(id, failed, note)| { id == "edit" && *failed && note.contains("snapshot") }),
        "{}",
        trace(&env, &out)
    );
    assert!(
        stderr(&out).contains("The first snapshot failed."),
        "{}",
        trace(&env, &out)
    );
    assert!(stderr(&out).contains("Checked 1 finding"));
    let j = journal(&env);
    assert_eq!(entries(&j, "task_claimed").len(), 1);
    assert!(entries(&j, "snapshot").is_empty());
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
}

#[test]
fn p_without_a_landing_choice_holds_delegated_edits_and_says_how_to_apply_them() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--trust"])
        .output()
        .unwrap();
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert!(
        err.contains("--land in-place") && err.contains("fusor land apply"),
        "{err}"
    );
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
}

fn mkfifo(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

// The supervisor hashes the folder's settings files with a plain read, which a pipe holds
// for ever. A launch never starts one while such a file is there.
#[test]
fn a_pipe_as_a_folder_settings_file_turns_delegation_off_and_nothing_hangs() {
    for (file, problem) in [
        (".claude/settings.json", "not a regular file"),
        (".fusor/settings.json", "not a regular file"),
        (".claude/settings.local.json", "larger than 1 MiB"),
    ] {
        let env = fix_repo();
        let path = env.repo_path().join(file);
        if problem == "not a regular file" {
            mkfifo(&path);
        } else {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![b' '; (1 << 20) + 1]).unwrap();
        }
        env.script(vec![(LEAD, vec![end("hello")])]);
        let out = env
            .fusor()
            .args(["-p", PROMPT, "--land", "hold", "--trust"])
            .args(["--output-format", "json"])
            .timeout(Duration::from_secs(30))
            .output()
            .unwrap();
        let e = stderr(&out);
        assert_eq!(out.status.code(), Some(0), "{file}: {e}");
        let note = format!(
            "fusor: {file} in this folder is {problem}, so the lead works alone (no sidekick). \
             Make it an ordinary file of at most 1 MiB, or remove it, to turn delegation on."
        );
        assert_eq!(e.lines().filter(|&line| line == note).count(), 1, "{e}");
        assert!(!e.contains("delegation off:"), "{e}");
        assert_eq!(tool_names(&env.requests_for(LEAD)[0]), solo_lead_tools());
        assert_eq!(
            json_out(&out.stdout)["fusor"]["delegation"],
            format!("off: {file} is {problem}")
        );
    }
}

#[test]
fn a_repository_git_refuses_keeps_scouting() {
    let env = Env::git(&[]);
    fs::remove_file(env.repo_path().join(".git/HEAD")).unwrap();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "hold", &[]);
    scouting_only(&env, &out, GIT_UNAVAILABLE);
    assert!(!stderr(&out).contains("git init"));
}

#[test]
fn a_repository_whose_head_commit_is_missing_keeps_scouting() {
    let env = Env::git(&[]);
    let sha = env.git_cmd(&["rev-parse", "HEAD"]);
    let sha = sha.trim();
    let object = env.repo_path().join(".git/objects").join(&sha[..2]);
    fs::remove_file(object.join(&sha[2..])).unwrap();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "hold", &[]);
    scouting_only(&env, &out, GIT_UNAVAILABLE);
    assert!(!stderr(&out).contains("git init"));
}

#[test]
fn a_bare_repository_keeps_scouting() {
    let env = outside_git();
    env.git_cmd(&["init", "-q", "--bare"]);
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "hold", &[]);
    scouting_only(&env, &out, GIT_UNAVAILABLE);
    assert!(!stderr(&out).contains("git init"));
}

#[test]
fn a_folder_under_a_dangling_git_link_keeps_scouting() {
    let env = outside_git();
    std::os::unix::fs::symlink("/nonexistent/x", env.repo_path().join(".git")).unwrap();
    let sub = env.repo_path().join("sub");
    fs::create_dir(&sub).unwrap();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = env
        .fusor()
        .current_dir(&sub)
        .args(["-p", PROMPT, "--trust", "--land", "hold"])
        .args(["--output-format", "json"])
        .output()
        .unwrap();
    scouting_only(&env, &out, GIT_UNAVAILABLE);
    assert!(!stderr(&out).contains("git init"));
}

#[test]
fn an_unusable_git_directory_cannot_inject_terminal_text() {
    let env = outside_git();
    let dir = env.repo_path().join("bad\n\x1b[31m\u{202e}name");
    fs::create_dir_all(dir.join(".git")).unwrap();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = env
        .fusor()
        .current_dir(&dir)
        .args([
            "-p",
            PROMPT,
            "--trust",
            "--land",
            "hold",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    let e = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{e}");
    assert_eq!(count_lines(&e, GIT_UNAVAILABLE), 1);
    assert!(!e.contains(['\x1b', '\u{202e}']));
}

#[test]
fn p_in_autocrlf_repo_keeps_scouting() {
    let env = fix_repo();
    env.git_cmd(&["config", "core.autocrlf", "true"]);
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    scouting_only(&env, &out, GIT_UNAVAILABLE);
    assert!(stderr(&out).contains("autocrlf"));
}

#[test]
fn p_with_a_misplaced_tasks_dir_scouts_without_creating_it() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("hello")])]);
    let out = env
        .fusor()
        .env("FUSOR_TASKS_DIR", env.repo_path().join("tasks"))
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        stderr(&out).contains("FUSOR_TASKS_DIR"),
        "{}",
        trace(&env, &out)
    );
    assert!(!env.repo_path().join("tasks").exists());
    assert!(!env.fusor_dir().join("repos").exists());
    assert!(tool_names(&env.requests_for(LEAD)[0]).contains(&"Delegate".into()));
}

// ---- the prompt and admission ----

#[test]
fn p_prompt_reaches_the_lead_once() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![plan_add("p1", "look"), end("done")])]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let reqs = env.requests_for(LEAD);
    assert!(reqs.len() >= 2, "{}", reqs.len());
    for r in &reqs[..2] {
        let text = r["messages"].to_string();
        assert_eq!(text.matches("prompt-marker-7f3a").count(), 1, "{text}");
    }
    let j = journal(&env);
    let human = entries(&j, "human_message");
    assert_eq!(human.len(), 1, "{j:#?}");
    assert_eq!(human[0]["text"], PROMPT);
}

#[test]
fn p_acceptance_without_allow_rule_is_denied() {
    let env = fix_repo();
    env.script(vec![(
        LEAD,
        vec![
            plan_add("p1", "the change"),
            delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
            end("refused"),
        ],
    )]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let results = tool_results(&env);
    let d1 = results
        .iter()
        .find(|(id, _, _)| id == "d1")
        .expect("Delegate's result");
    assert!(d1.1, "{d1:?}");
    assert!(d1.2.contains(CHECK), "{d1:?}");
    assert!(env.requests_for(SIDEKICK).is_empty());
    let lead = env.lead_dir();
    let session = lead.file_name().unwrap();
    assert!(!env.tasks_dir().join(session).join("t1").exists());
}

// ---- final gates ----

#[test]
fn p_final_gate_failure_does_not_land() {
    // check.sh passes for the task's change alone; the lead's own edit, synced to the tip at
    // the end, makes it fail there.
    let env = Env::git(&[
        ("a.txt", "broken\n"),
        ("check.sh", "grep -q fixed a.txt && test ! -e broken.txt\n"),
    ]);
    env.permissions(&[&format!("Bash({CHECK})"), "Edit(broken.txt)"], &[]);
    env.script(vec![
        (
            LEAD,
            vec![
                plan_add("p1", "the change"),
                delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
                end("waiting"),
                accept("a1", "t1"),
                tool_call(
                    "w1",
                    "Write",
                    json!({"file_path": "broken.txt", "content": "x\n"}),
                    cheap(),
                )
                .into(),
                end("done; cannot fix it"),
            ],
        ),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let j = journal(&env);
    let finals = entries(&j, "final_gates");
    assert!(finals.len() >= 2, "{j:#?}");
    assert!(finals.iter().all(|f| f["passed"] == false), "{j:#?}");
    assert!(entries(&j, "landed").is_empty(), "{j:#?}");
    // The result says why it needs you, and keeps M0's contract for a completed turn
    // (final review m4).
    let v = json_out(&out.stdout);
    assert_eq!(v["subtype"], "success", "{v:#}");
    let o = &v["fusor"]["outcome"];
    assert_eq!(o["kind"], "completed", "{v:#}");
    assert_eq!(o["needs_you"], true, "{v:#}");
    assert_eq!(o["left"]["final_gates_failed"], true, "{v:#}");
    assert_eq!(o["left"]["final_refused"], Value::Null, "{v:#}");
    assert_eq!(o["left"]["landings"], json!([]), "{v:#}");
    assert_eq!(v["fusor"]["landed"], json!([]));
    assert_eq!(v["fusor"]["held"], json!([]));
    assert!(!stderr(&out).contains("fusor: landed "));
    assert_eq!(o["left"]["pending"][0]["task"], "t1", "{v:#}");
    assert_eq!(
        o["left"]["pending"][0]["not_landed"], "final_gates_failed",
        "{v:#}"
    );
}

// ---- executable config (Review Focus 2, Ruling 68) ----

/// A repo whose hooks live in `.githooks` (core.hooksPath), with an executable pre-commit
/// hook that would write a marker if it ever ran, and a check that the hook was changed.
/// M0's protected paths keep a tool call off `.githooks/` in an unattended run, so the
/// sidekick changes it through a script of the repo's own, as a build step might.
fn hook_repo() -> (Env, PathBuf) {
    let env = Env::git(&[
        ("check.sh", "grep -q changed .githooks/pre-commit\n"),
        ("edit-hook.sh", "echo '# changed' >> .githooks/pre-commit\n"),
    ]);
    let marker = env.markers.path().join("hook-ran");
    let hook = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    let path = env.repo_path().join(".githooks/pre-commit");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, &hook).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    env.git_cmd(&["add", "-A"]);
    env.git_cmd(&["commit", "-q", "-m", "hook"]);
    // Set only now, so the fixture's own commit ran no hook.
    env.git_cmd(&["config", "core.hooksPath", ".githooks"]);
    env.permissions(&[&format!("Bash({CHECK})"), "Bash(sh edit-hook.sh)"], &[]);
    env.script(vec![
        (
            LEAD,
            lead_delegates(&brief(&[".githooks/pre-commit"], &[CHECK], false)),
        ),
        (SIDEKICK, sidekick(&[], &["sh edit-hook.sh"])),
    ]);
    (env, marker)
}

fn lead_meta(env: &Env) -> Value {
    serde_json::from_str(&fs::read_to_string(env.lead_dir().join("meta.json")).unwrap()).unwrap()
}

#[test]
fn p_in_place_holds_in_tree_hook_change() {
    let (env, marker) = hook_repo();
    let before = user_file(&env, ".githooks/pre-commit");
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, ".githooks/pre-commit"), before);
    assert!(!marker.exists(), "the hook ran");
    let j = journal(&env);
    // The result was flagged as an in-tree program (Review Focus 2).
    let results = entries(&j, "task_result");
    assert!(
        results.iter().any(|r| r["result"]["flags"]
            .as_array()
            .is_some_and(|f| f.iter().any(|f| f["kind"] == "in_tree_program"))),
        "{j:#?}"
    );
    // Accepted into the merge queue, where the merge-time approval nobody can give parks it.
    assert_eq!(moves_to(&j, 1, "merge_queue").len(), 1, "{j:#?}");
    assert_eq!(moves_to(&j, 1, "parked").len(), 1, "{j:#?}");
    let parked = entries(&j, "parked");
    assert_eq!(parked[0]["reason"], "exec_config", "{j:#?}");
    assert!(entries(&j, "merged").is_empty(), "{j:#?}");
    assert_eq!(lead_meta(&env)["approve_exec_config"], false);
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["approve_exec_config"], false, "{v:#}");
    assert!(stderr(&out).contains("t1"), "{}", trace(&env, &out));
}

#[test]
fn p_approve_exec_config_merges_and_lands_hook_change() {
    let (env, marker) = hook_repo();
    let out = run(&env, "in-place", &["--approve-exec-config"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let hook = user_file(&env, ".githooks/pre-commit").unwrap();
    assert!(hook.contains("# changed"), "{hook}");
    assert!(!marker.exists(), "the hook ran");
    let j = journal(&env);
    assert!(moves_to(&j, 1, "parked").is_empty(), "{j:#?}");
    assert_eq!(entries(&j, "merged").len(), 1, "{j:#?}");
    let init = entries(&j, "session_init");
    assert_eq!(init[0]["approve_exec_config"], true);
    // The merge-time approval was answered up front, never asked (Ruling 68).
    let approvals = entries(&j, "approval");
    assert!(
        approvals
            .iter()
            .any(|a| a["answer"]["source"] == "up_front"),
        "{j:#?}"
    );
    assert_eq!(lead_meta(&env)["approve_exec_config"], true);
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["approve_exec_config"], true, "{v:#}");
}

#[test]
fn p_approve_exec_config_still_holds_removed_test() {
    let env = Env::git(&[("tests/a_test.sh", "true\n")]);
    env.permissions(&["Bash(test -f done.txt)", "Bash(rm tests/a_test.sh)"], &[]);
    env.script(vec![
        (
            LEAD,
            lead_delegates(&brief(
                &["done.txt", "tests/a_test.sh"],
                &["test -f done.txt"],
                true,
            )),
        ),
        (
            SIDEKICK,
            sidekick(&[("done.txt", "done\n")], &["rm tests/a_test.sh"]),
        ),
    ]);
    let out = run(&env, "in-place", &["--approve-exec-config"]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    assert_eq!(
        user_file(&env, "tests/a_test.sh").as_deref(),
        Some("true\n")
    );
    assert_eq!(user_file(&env, "done.txt"), None);
    let j = journal(&env);
    let held = entries(&j, "landing_held");
    assert_eq!(held.len(), 1, "{j:#?}");
    assert!(
        held[0]["reason"].to_string().contains("removed_test"),
        "{j:#?}"
    );
    // The hold is the run's Final landing, not a merge's.
    let finals: Vec<&Value> = entries(&j, "landing_queued")
        .into_iter()
        .filter(|e| e["kind"].get("final").is_some())
        .collect();
    assert_eq!(finals.len(), 1, "{j:#?}");
    assert_eq!(held[0]["landing"], finals[0]["landing"], "{j:#?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["landed"], json!([]));
    assert_eq!(v["fusor"]["held"][0]["landing"], held[0]["landing"]);
    assert!(line_starting(&stderr(&out), "fusor: holding ").contains("removed_test"));
}

#[test]
fn p_approve_exec_config_keeps_deny_rules() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[&format!("Bash({CHECK})")]);
    env.script(vec![(
        LEAD,
        vec![
            plan_add("p1", "the change"),
            delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
            end("refused"),
        ],
    )]);
    let out = run(&env, "in-place", &["--approve-exec-config"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let d1 = tool_results(&env)
        .into_iter()
        .find(|(id, _, _)| id == "d1")
        .expect("Delegate's result");
    assert!(d1.1 && d1.2.contains(CHECK), "{d1:?}");
    assert!(env.requests_for(SIDEKICK).is_empty());
}

#[test]
fn approve_exec_config_without_p_is_usage_error() {
    let env = fix_repo();
    let out = env.fusor().arg("--approve-exec-config").output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        stderr(&out).contains("--approve-exec-config needs -p"),
        "{}",
        stderr(&out)
    );
}

// ---- limits and signals ----

#[test]
fn p_budget_hit_with_task_in_review_finishes_queue_and_parks() {
    // Two tasks: the lead accepts t1 in a turn that spends past the budget, so the run ends
    // at the limit with t1 in the merge queue and t2 not done. The queue is finished and t1
    // lands; t2 is parked and reported.
    let env = Env::git(&[("a.txt", "broken\n"), ("check.sh", "grep -q fixed a.txt\n")]);
    env.permissions(&[&format!("Bash({CHECK})"), "Bash(test -f two.txt)"], &[]);
    let expensive = usage(100_000, 0, 0, 5);
    env.script(vec![
        (
            LEAD,
            vec![
                plan_add("p1", "one"),
                plan_add("p2", "two"),
                delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
                delegate(
                    "d2",
                    "s2",
                    &brief(&["two.txt"], &["test -f two.txt"], false),
                ),
                end("waiting"),
                tool_call(
                    "a1",
                    "TaskReview",
                    json!({"action": "accept", "task": "t1"}),
                    expensive,
                )
                .into(),
                end("done"),
            ],
        ),
        (
            "claude-haiku-5-5/t1",
            sidekick(&[("a.txt", "fixed\n")], &[]),
        ),
        ("claude-haiku-5-5/t2", sidekick(&[("two.txt", "2\n")], &[])),
    ]);
    let out = run(&env, "in-place", &["--max-budget-usd", "0.10"]);
    assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
    assert_eq!(
        user_file(&env, "a.txt").as_deref(),
        Some("fixed\n"),
        "{}",
        trace(&env, &out)
    );
    let j = journal(&env);
    assert_eq!(moves_to(&j, 1, "merged").len(), 1, "{j:#?}");
    assert_eq!(moves_to(&j, 2, "parked").len(), 1, "{j:#?}");
    let e = stderr(&out);
    assert!(e.contains("parked") && e.contains("t2"), "{e}");
    let v = json_out(&out.stdout);
    assert_eq!(v["subtype"], "error_max_budget_usd", "{v:#}");
    assert_eq!(
        v["fusor"]["outcome"]["left"]["parked"],
        json!(["t2"]),
        "{v:#}"
    );
}

#[test]
fn p_sigint_during_end_run_merge_gate_exits_130() {
    // The lead spends past the budget in the turn that accepts t1, so the run ends at the
    // limit with t1 in the merge queue, and end_run runs t1's merge gate. The signal comes
    // while that gate runs, after the lead's session has returned: the run is still an
    // interrupt, and nothing lands.
    let env = fix_repo_with_check_waiting_in_the_merge_gate();
    let started = env.markers.path().join("merge-gate-started");
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (
            LEAD,
            vec![
                plan_add("p1", "one"),
                delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
                end("waiting"),
                tool_call(
                    "a1",
                    "TaskReview",
                    json!({"action": "accept", "task": "t1"}),
                    usage(100_000, 0, 0, 5),
                )
                .into(),
                end("done"),
            ],
        ),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let child = env
        .fusor_std()
        .args([
            "-p",
            PROMPT,
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
        ])
        .args(["--max-budget-usd", "0.10"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    while !started.exists() {
        assert!(Instant::now() < deadline, "the merge gate never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["outcome"]["kind"], "interrupted", "{v:#}");
    assert_eq!(v["fusor"]["outcome"]["exit_code"], 130, "{v:#}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    let j = journal(&env);
    assert!(entries(&j, "landed").is_empty(), "{j:#?}");
    assert_eq!(entries(&j, "supervisor_stopped").len(), 1, "{j:#?}");
}

/// [`fix_repo`], whose check waits in its second run over the fixed file, the merge gate
/// (the task's own gate is the first), after writing a marker the test waits on.
fn fix_repo_with_check_waiting_in_the_merge_gate() -> Env {
    let env = Env::git(&[("a.txt", "broken\n")]);
    let m = env.markers.path();
    let check = format!(
        "if grep -q fixed a.txt; then\n\
         \x20 n=$(( $(cat '{c}' 2>/dev/null || echo 0) + 1 )); echo $n > '{c}'\n\
         \x20 if [ $n -ge 2 ]; then touch '{s}'; sleep 50; fi\n\
         fi\n\
         grep -q fixed a.txt\n",
        c = m.join("fixed-runs").display(),
        s = m.join("merge-gate-started").display(),
    );
    fs::write(env.repo_path().join("check.sh"), check).unwrap();
    env.git_cmd(&["add", "-A"]);
    env.git_cmd(&["commit", "-q", "-m", "check"]);
    env
}

#[test]
fn p_sigint_cancels_running_sidekick_and_journals_it() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (
            SIDEKICK,
            vec![delayed(end_turn("late", cheap()), Duration::from_secs(120))],
        ),
    ]);
    let child = env
        .fusor_std()
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The sidekick's request is in flight: its reply is held for two minutes.
    let deadline = Instant::now() + Duration::from_secs(90);
    while env.requests_for(SIDEKICK).is_empty() {
        assert!(Instant::now() < deadline, "the sidekick never asked");
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", trace(&env, &out));
    let j = journal(&env);
    assert_eq!(moves_to(&j, 1, "cancelled").len(), 1, "{j:#?}");
    let cancelled = entries(&j, "cancelled");
    assert_eq!(cancelled.len(), 1, "{j:#?}");
    assert_eq!(cancelled[0]["reason"], "interrupted");
    let children = env.child_dirs();
    assert_eq!(children.len(), 1);
    let log = read_log(&children[0]);
    assert_eq!(events(&log, "session_ended").len(), 1, "{log:#?}");
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
}

// ---- spend ----

#[test]
fn p_result_cost_includes_sidekick_spend() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![
        (LEAD, lead_delegates(&brief(&["a.txt"], &[CHECK], false))),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    let lead = logged_cost(&env.lead_dir());
    let sidekicks: Decimal = env.child_dirs().iter().map(|d| logged_cost(d)).sum();
    assert!(sidekicks > Decimal::ZERO);
    assert_eq!(
        decimal(&v["fusor"]["total_cost_usd"]),
        lead + sidekicks,
        "{v:#}"
    );
    assert_eq!(decimal(&v["fusor"]["sidekick_usd"]), sidekicks, "{v:#}");
    let f = v["total_cost_usd"].as_f64().unwrap();
    let want: f64 = (lead + sidekicks).to_string().parse().unwrap();
    assert!((f - want).abs() < 1e-12, "{f} vs {want}");
    // Both models appear in the per-model usage.
    assert!(
        v["fusor"]["model_usage"]
            .get(format!("anthropic:{SIDEKICK}"))
            .is_some(),
        "{v:#}"
    );
}

// ---- an OpenAI sidekick ----

const LUNA: &str = "gpt-6-luna";

/// `sidekick` on the OpenAI mock: read each file and patch its one line from `old` to
/// `new` with apply_patch, then report Done.
fn openai_sidekick(files: &[(&str, &str, &str)]) -> Vec<Reply> {
    let u = || openai_usage(1000, 200, 300, 100);
    let mut s: Vec<Reply> = Vec::new();
    for (i, (p, old, new)) in files.iter().enumerate() {
        s.push(openai_tool_call(&format!("r{i}"), "Read", json!({ "file_path": p }), u()).into());
        s.push(
            openai_patch_call(
                &format!("p{i}"),
                json!({"type": "update_file", "path": p, "diff": format!("@@\n-{old}\n+{new}\n")}),
                u(),
            )
            .into(),
        );
    }
    s.push(
        openai_tool_call(
            "rep",
            "Report",
            json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": "done"}),
            u(),
        )
        .into(),
    );
    s
}

/// The one stderr line that starts with `prefix`.
fn line_starting<'a>(stderr: &'a str, prefix: &str) -> &'a str {
    let lines: Vec<&str> = stderr.lines().filter(|l| l.starts_with(prefix)).collect();
    assert_eq!(lines.len(), 1, "{prefix}: {stderr}");
    lines[0]
}

#[test]
fn p_delegates_to_an_openai_sidekick_and_reports_its_cost() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![(
        LEAD,
        lead_delegates(&brief(&["a.txt"], &[CHECK], false)),
    )]);
    env.script_openai(openai_sidekick(&[("a.txt", "broken", "fixed")]));
    let out = run_with_openai(&env, "in-place", &["--sidekick-model", "openai:gpt-6-luna"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    // The lead's requests reach the Anthropic mock only, the sidekick's the OpenAI mock only.
    let lead_reqs: Vec<Value> = env.requests().iter().map(body).collect();
    assert!(!lead_reqs.is_empty());
    assert!(
        lead_reqs.iter().all(|b| b["model"] == LEAD),
        "{lead_reqs:#?}"
    );
    let side_reqs: Vec<Value> = env.openai_requests().iter().map(body).collect();
    assert!(!side_reqs.is_empty());
    assert!(
        side_reqs.iter().all(|b| b["model"] == LUNA),
        "{side_reqs:#?}"
    );
    for r in env.openai_requests() {
        let auth = r.headers.get("authorization").unwrap().to_str().unwrap();
        assert_eq!(auth, format!("Bearer {}", common::OPENAI_TEST_KEY));
    }
    // Luna edits through the native apply_patch tool, and its result goes back as the call's
    // output.
    let tools = side_reqs[0]["tools"].as_array().unwrap();
    assert!(
        tools.contains(&json!({"type": "apply_patch"})),
        "{tools:#?}"
    );
    assert!(
        !tools
            .iter()
            .any(|t| t["name"] == "Edit" || t["name"] == "Write")
    );
    let outputs: Vec<&Value> = side_reqs
        .iter()
        .flat_map(|b| b["input"].as_array().unwrap())
        .filter(|i| i["type"] == "apply_patch_call_output")
        .collect();
    assert!(!outputs.is_empty(), "{side_reqs:#?}");
    assert!(
        outputs.iter().all(|o| o["status"] == "completed"),
        "{outputs:#?}"
    );
    // The sidekick session logged its turns at the OpenAI model.
    let child = &env.child_dirs()[0];
    assert_eq!(events(&read_log(child), "model_turn")[0]["model"], LUNA);

    let v = json_out(&out.stdout);
    let by_model = v["fusor"]["cost_by_model"].as_object().unwrap();
    let keys: Vec<&str> = by_model.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["anthropic:claude-opus-5-5", "openai:gpt-6-luna"],
        "{v:#}"
    );
    let sum: Decimal = by_model.values().map(decimal).sum();
    assert_eq!(sum, decimal(&v["fusor"]["total_cost_usd"]), "{v:#}");
    assert_eq!(
        decimal(&by_model["openai:gpt-6-luna"]),
        logged_cost(child),
        "{v:#}"
    );
    assert!(decimal(&by_model["openai:gpt-6-luna"]) > Decimal::ZERO);
    assert_eq!(v["fusor"]["prices_as_of"], "2026-11-11", "{v:#}");

    // One stderr cost line naming both models.
    let e = stderr(&out);
    let cost = line_starting(&e, "fusor: cost ");
    assert!(
        cost.contains(&format!(
            "${}",
            v["fusor"]["total_cost_usd"].as_str().unwrap()
        )),
        "{cost}"
    );
    assert!(cost.contains("lead anthropic:claude-opus-5-5 $"), "{cost}");
    assert!(cost.contains("sidekick openai:gpt-6-luna $"), "{cost}");
    assert!(cost.contains("prices as of 2026-11-11"), "{cost}");
}

#[test]
fn pinned_ttl_setting_wins() {
    // Plan 3, Ruling P4: `providers.<id>.cacheTtl` in ~/.fusor/settings.json pins each
    // provider's tier over its default (Anthropic long, OpenAI short); the same key in
    // Claude Code's settings is not Fusor's and changes nothing.
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.write_fusor_settings(json!({"providers": {
        "anthropic": {"baseUrl": env.mock.uri(), "cacheTtl": "short"},
        "openai": {"baseUrl": env.openai.uri(), "cacheTtl": "long"},
    }}));
    env.script(vec![(
        LEAD,
        lead_delegates(&brief(&["a.txt"], &[CHECK], false)),
    )]);
    env.script_openai(openai_sidekick(&[("a.txt", "broken", "fixed")]));
    let out = run_with_openai(&env, "in-place", &["--sidekick-model", "openai:gpt-6-luna"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));

    // The lead writes Anthropic's five-minute tier.
    let lead_reqs: Vec<Value> = env.requests().iter().map(body).collect();
    assert!(!lead_reqs.is_empty());
    for b in &lead_reqs {
        assert_eq!(
            b["cache_control"],
            json!({"type": "ephemeral", "ttl": "5m"}),
            "{b:#}"
        );
    }
    // Luna asks OpenAI for the 12-hour lifetime.
    let side_reqs: Vec<Value> = env.openai_requests().iter().map(body).collect();
    assert!(!side_reqs.is_empty());
    for b in &side_reqs {
        assert_eq!(b["prompt_cache_options"], json!({"ttl": "12h"}), "{b:#}");
    }
    // Each session's log records its own tier.
    let lead_log = read_log(&env.lead_dir());
    let lead_meta = &events(&lead_log, "session_started")[0]["meta"];
    assert_eq!(lead_meta["cache_intent"], "short");
    assert_eq!(lead_meta["cache_tier"], "5m");
    let child = read_log(&env.child_dirs()[0]);
    let child_meta = &events(&child, "session_started")[0]["meta"];
    assert_eq!(child_meta["cache_intent"], "long");
    assert_eq!(child_meta["cache_tier"], "12h");
}

fn check_lead_tier(env: &Env, flags: &[&str], ttl: &str) -> Output {
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = run(env, "in-place", flags);
    assert_eq!(out.status.code(), Some(0), "{}", trace(env, &out));
    let reqs = env.requests_for(LEAD);
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0]["cache_control"],
        json!({"type": "ephemeral", "ttl": ttl})
    );
    let log = read_log(&env.lead_dir());
    for meta in [
        &events(&log, "session_started")[0]["meta"],
        &env.metas()[0].1,
    ] {
        assert_eq!(
            meta["cache_intent"],
            if ttl == "1h" { "long" } else { "short" }
        );
        assert_eq!(meta["cache_tier"], ttl);
    }
    out
}

#[test]
fn a_headless_run_without_delegation_uses_the_short_tier() {
    check_lead_tier(&fix_repo(), &["--no-delegate"], "5m");

    check_lead_tier(&fix_repo(), &["--sidekick-model", "none"], "5m");
}

#[test]
fn scouting_keeps_the_long_tier_without_storage_or_a_snapshot() {
    let env = fix_repo();
    fs::write(env.fusor_dir().join("repos"), "blocked").unwrap();
    assert!(stderr(&check_lead_tier(&env, &[], "1h")).contains("Your sidekick can scout"));
    let env = fix_repo();
    fs::File::create(env.repo_path().join(".gitattributes"))
        .unwrap()
        .set_len((1 << 20) + 1)
        .unwrap();
    let err = stderr(&check_lead_tier(&env, &[], "1h"));
    assert!(err.contains(SCOUT_AND_EDIT), "{err}");
    assert!(!env.fusor_dir().join("repos").exists());
    assert_eq!(
        line_starting(&err, "fusor: the sidekick is "),
        "fusor: the sidekick is claude-haiku-5-5, the same-vendor fallback"
    );
}

#[test]
fn a_headless_run_with_delegation_keeps_the_long_tier() {
    check_lead_tier(&fix_repo(), &[], "1h");
}

#[test]
fn a_pinned_tier_the_model_lacks_falls_back_by_intent_and_says_so() {
    let env = Env::new();
    env.write_fusor_settings(json!({"providers": {"openrouter": {
        "baseUrl": format!("{}/api", env.openrouter.uri()),
        "cacheTtl": "1h"
    }}}));
    let reply = openrouter_end_turn("done", openrouter_usage(2000, 1000, 500, 200, 50));
    env.script_openrouter(vec![(OR_SIDEKICK, vec![reply.into()])]);
    let out = env
        .fusor()
        .env("OPENROUTER_API_KEY", common::OPENROUTER_TEST_KEY)
        .args(["-p", PROMPT, "--no-delegate", "--trust"])
        .args(["--model", &format!("openrouter:{OR_SIDEKICK}")])
        .output()
        .unwrap();
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    let note = err
        .lines()
        .find(|line| !line.starts_with("fusor: trusting "))
        .unwrap();
    assert!(
        note.contains(OR_SIDEKICK) && note.contains("1h") && note.contains("12h"),
        "{err}"
    );
    assert_eq!(err.matches("cacheTtl").count(), 1, "{err}");
    let req = body(&env.openrouter_requests()[0]);
    assert_eq!(req["prompt_cache_options"], json!({"ttl": "12h"}));
    let meta = &env.metas()[0].1;
    assert_eq!(meta["cache_intent"], "long");
    assert_eq!(meta["cache_tier"], "12h");
}

#[test]
fn only_an_unavailable_named_tier_needs_a_note() {
    for (model, pin, tier, note) in [
        ("openai:gpt-6-luna", "12h", "12h", false),
        ("openai:gpt-5.5", "long", "auto", false),
        ("openai:gpt-5.5", "12h", "auto", true),
    ] {
        let env = Env::new();
        env.write_fusor_settings(json!({"providers": {"openai": {
            "baseUrl": env.openai.uri(), "cacheTtl": pin
        }}}));
        fs::write(
            env.fusor_dir().join("prices.json"),
            json!({"models": {"openai:gpt-5.5": {"base": {
                "input": "1", "output": "2", "cache_read": "0.1", "cache_write": {}
            }}}})
            .to_string(),
        )
        .unwrap();
        let reply = common::openai_end_turn("done", openai_usage(100, 0, 10, 0));
        env.script_openai(vec![reply.into()]);
        let out = env
            .fusor()
            .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
            .args(["-p", PROMPT, "--no-delegate", "--trust", "--model", model])
            .output()
            .unwrap();
        let err = stderr(&out);
        assert!(out.status.success(), "{err}");
        let notes: Vec<_> = err
            .lines()
            .filter(|line| line.contains("cacheTtl"))
            .collect();
        assert_eq!(notes.len(), usize::from(note), "{err}");
        if note {
            assert!(notes[0].contains(pin) && notes[0].contains(tier), "{err}");
            // Even a custom model with no known context window gets this note first.
            assert_eq!(
                err.lines()
                    .find(|line| !line.starts_with("fusor: trusting ")),
                Some(notes[0]),
                "{err}"
            );
        }
        let meta = &env.metas()[0].1;
        assert_eq!(meta["cache_intent"], "long");
        assert_eq!(meta["cache_tier"], tier);
    }
}

#[test]
fn an_explicit_cache_setting_wins() {
    let env = fix_repo();
    env.write_fusor_settings(json!({"providers": {
        "anthropic": {"baseUrl": env.mock.uri(), "cacheTtl": "long"}
    }}));
    check_lead_tier(&env, &["--no-delegate"], "1h");
}

#[test]
fn a_cache_ttl_in_claude_settings_is_not_fusors() {
    let env = fix_repo();
    env.write_claude_settings(json!({"providers": {"anthropic": {"cacheTtl": "long"}}}));
    check_lead_tier(&env, &["--no-delegate"], "5m");
}

#[test]
fn p_openai_sidekick_without_key_exits_2_naming_it() {
    let env = fix_repo();
    let out = env
        .fusor()
        .env_remove("OPENAI_API_KEY")
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .args(["--sidekick-model", "openai:gpt-6-luna"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(stderr(&out).contains("OPENAI_API_KEY"), "{}", stderr(&out));
    assert!(env.requests().is_empty());
    assert!(env.openai_requests().is_empty());
    assert!(env.sessions().is_empty(), "no session before the key check");
}

#[test]
fn a_delegating_print_run_keeps_its_stderr_line_order() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = run(&env, "in-place", &[]);
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    let destination = err.find("fusor: sending code to ").unwrap();
    let sidekick = err.find("fusor: the sidekick is ").unwrap();
    let scout = err.find(SCOUT_AND_EDIT).unwrap();
    assert!(destination < sidekick && sidekick < scout, "{err}");
    assert!(!err.contains("preparing a private copy"));
}

#[test]
fn a_misplaced_tasks_directory_still_says_where_code_goes() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = env
        .fusor()
        .env("FUSOR_TASKS_DIR", env.repo_path().join("tasks"))
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("FUSOR_TASKS_DIR"), "{err}");
    assert_eq!(
        line_starting(&err, "fusor: sending code to "),
        "fusor: sending code to anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5)"
    );
    assert_eq!(
        line_starting(&err, "fusor: the sidekick is "),
        "fusor: the sidekick is claude-haiku-5-5, the same-vendor fallback"
    );
}

#[test]
fn p_prints_destinations_at_start() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = run_with_openai(&env, "in-place", &["--sidekick-model", "openai:gpt-6-luna"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let e = stderr(&out);
    assert_eq!(
        line_starting(&e, "fusor: sending code to "),
        "fusor: sending code to anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna)"
    );
    // It comes before the cost line.
    assert!(
        e.find("sending code").unwrap() < e.find("fusor: cost ").unwrap(),
        "{e}"
    );

    // One provider for both, and the lead alone without delegation.
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(
        line_starting(&stderr(&out), "fusor: sending code to "),
        "fusor: sending code to anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5)"
    );
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = run(&env, "in-place", &["--no-delegate"]);
    assert_eq!(
        line_starting(&stderr(&out), "fusor: sending code to "),
        "fusor: sending code to anthropic (lead claude-opus-5-5)"
    );
}

#[test]
fn p_reports_stale_prices() {
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    // A day after the table's date, whatever today is, so this half never expires.
    let out = env
        .fusor()
        .env("FUSOR_TEST_TODAY", "2026-11-12")
        .args([
            "-p",
            PROMPT,
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let cost = stderr(&out);
    let cost = line_starting(&cost, "fusor: cost ");
    assert!(!cost.contains("stale"), "{cost}");
    assert_eq!(json_out(&out.stdout)["fusor"]["prices"]["stale"], false);

    // Long after the table's date, the line and the result say it may be stale.
    let env = fix_repo();
    env.script(vec![(LEAD, vec![end("done")])]);
    let out = env
        .fusor()
        .env("FUSOR_TEST_TODAY", "2027-06-01")
        .args([
            "-p",
            PROMPT,
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let e = stderr(&out);
    let cost = line_starting(&e, "fusor: cost ");
    assert!(
        cost.ends_with("prices as of 2026-11-11 (estimate may be stale)"),
        "{cost}"
    );
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["prices"]["stale"], true, "{v:#}");
    // `fusor stats` says so too.
    let stats = env
        .fusor()
        .env("FUSOR_TEST_TODAY", "2027-06-01")
        .args(["stats", "last"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&stats.stdout);
    assert!(
        text.contains("Prices as of 2026-11-11 (estimate may be stale)"),
        "{text}"
    );
}

// ---- a sidekick the provider pauses ----

/// Answers the sidekick's first request with a Read call that costs something and every
/// later one with a 429 spend cap, which pauses it.
struct SidekickThenSpendCap {
    calls: std::sync::atomic::AtomicUsize,
}

impl wiremock::Respond for SidekickThenSpendCap {
    fn respond(&self, _: &wiremock::Request) -> wiremock::ResponseTemplate {
        use std::sync::atomic::Ordering;
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let read = tool_call("r0", "Read", json!({"file_path": "a.txt"}), cheap());
            return wiremock::ResponseTemplate::new(200).set_body_raw(read, "text/event-stream");
        }
        wiremock::ResponseTemplate::new(429).set_body_json(json!({
            "type": "error",
            "error": {
                "type": "rate_limit_error",
                "message": "You have reached your API usage limits.",
                "details": {"error_code": "enforced_spend_limit_reached"}
            }
        }))
    }
}

#[test]
fn p_paused_sidekick_spend_is_in_the_cost_by_model_and_cost_line() {
    use wiremock::matchers::{body_partial_json, method, path};
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![(
        LEAD,
        vec![
            plan_add("p1", "the change"),
            delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
            end("waiting"),
            end("done"),
        ],
    )]);
    env.rt.block_on(
        wiremock::Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_partial_json(json!({"model": SIDEKICK})))
            .respond_with(SidekickThenSpendCap {
                calls: std::sync::atomic::AtomicUsize::new(0),
            })
            .with_priority(1)
            .mount(&env.mock),
    );
    let out = run(&env, "in-place", &[]);
    let v = json_out(&out.stdout);
    // The run names the paused task in its result.
    let paused = v["fusor"]["outcome"]["left"]["paused"].as_array().cloned();
    assert!(
        paused.as_ref().is_some_and(|p| p
            .iter()
            .any(|t| t["task"] == "t1" && t["error_class"] == "spend_cap")),
        "{v:#}\n{}",
        trace(&env, &out)
    );
    // Its spend before the pause is in the per-model cost and the cost line.
    let child = &env.child_dirs()[0];
    let spent = logged_cost(child);
    assert!(spent > Decimal::ZERO);
    let by_model = v["fusor"]["cost_by_model"].as_object().unwrap();
    let key = format!("anthropic:{SIDEKICK}");
    assert_eq!(decimal(&by_model[&key]), spent, "{v:#}");
    let e = stderr(&out);
    let cost = line_starting(&e, "fusor: cost ");
    assert!(cost.contains(&format!("sidekick {key} $")), "{cost}");
    assert!(
        e.lines()
            .any(|l| l.starts_with("fusor: task t1 paused: spend_cap")),
        "{e}"
    );
}

// ---- one OpenRouter key for both ----

const OR_LEAD: &str = "anthropic/claude-opus-5.5";
const OR_SIDEKICK: &str = "openai/gpt-6-luna";

const OR_CLAUDE_SIDEKICK: &str = "anthropic/claude-haiku-5.5";

/// One scripted OpenRouter turn calling tool `name` with `input`.
fn or_call(id: &str, name: &str, input: Value) -> Reply {
    openrouter_tool_call(id, name, input, openrouter_usage(2000, 1000, 500, 200, 50)).into()
}

/// `lead_delegates` on the OpenRouter mock, with `side` scripted for `side_model`.
fn openrouter_scripts(
    b: &Value,
    side_model: &'static str,
    mut side: Vec<Reply>,
) -> Vec<(&'static str, Vec<Reply>)> {
    let u = || openrouter_usage(2000, 1000, 500, 200, 50);
    let lead = vec![
        or_call("p1", "Plan", json!({"action": "add", "text": "the change"})),
        or_call(
            "d1",
            "Delegate",
            json!({"action": "start", "step": "s1", "brief": b}),
        ),
        openrouter_end_turn("waiting", u()).into(),
        or_call(
            "a1",
            "TaskReview",
            json!({"action": "accept", "task": "t1"}),
        ),
        openrouter_end_turn("done", u()).into(),
    ];
    side.push(or_call(
        "rep",
        "Report",
        json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": "done"}),
    ));
    vec![(OR_LEAD, lead), (side_model, side)]
}

/// A GPT sidekick through OpenRouter: read each file and patch its one line from `old` to
/// `new` with apply_patch, called as a function.
fn openrouter_gpt_side(files: &[(&str, &str, &str)]) -> Vec<Reply> {
    let mut side = Vec::new();
    for (i, (p, old, new)) in files.iter().enumerate() {
        side.push(or_call(&format!("r{i}"), "Read", json!({ "file_path": p })));
        side.push(or_call(
            &format!("p{i}"),
            "apply_patch",
            json!({"type": "update_file", "path": p, "diff": format!("@@\n-{old}\n+{new}\n")}),
        ));
    }
    side
}

/// The tool names a Chat Completions body offers.
fn offered(b: &Value) -> Vec<String> {
    b["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn p_runs_lead_and_sidekick_through_one_openrouter_key() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script_openrouter(openrouter_scripts(
        &brief(&["a.txt"], &[CHECK], false),
        OR_SIDEKICK,
        openrouter_gpt_side(&[("a.txt", "broken", "fixed")]),
    ));
    // Only the OpenRouter key is set.
    let out = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env("OPENROUTER_API_KEY", common::OPENROUTER_TEST_KEY)
        .args([
            "-p",
            PROMPT,
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
        ])
        .args(["--model", &format!("openrouter:{OR_LEAD}")])
        .args(["--sidekick-model", &format!("openrouter:{OR_SIDEKICK}")])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    assert!(env.requests().is_empty());
    assert!(env.openai_requests().is_empty());

    // Both models went to the one mock with the one key, each with its own sticky session,
    // no data collection and no provider order.
    let reqs = env.openrouter_requests();
    let mut sessions: Vec<(String, String)> = Vec::new();
    for r in &reqs {
        let auth = r.headers.get("authorization").unwrap().to_str().unwrap();
        assert_eq!(auth, format!("Bearer {}", common::OPENROUTER_TEST_KEY));
        let b = body(r);
        assert_eq!(
            b["provider"],
            json!({"data_collection": "deny", "zdr": false}),
            "{b:#}"
        );
        let model = b["model"].as_str().unwrap().to_owned();
        let session = b["session_id"].as_str().unwrap().to_owned();
        if !sessions.contains(&(model.clone(), session.clone())) {
            sessions.push((model, session));
        }
    }
    let models: Vec<&str> = sessions.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(models, [OR_LEAD, OR_SIDEKICK], "{sessions:?}");
    assert_ne!(sessions[0].1, sessions[1].1);
    // The Claude upstream gets its cache marker; the OpenAI one does not.
    let lead_body = body(&reqs[0]);
    assert_eq!(
        lead_body["cache_control"]["type"], "ephemeral",
        "{lead_body:#}"
    );
    let side_body = reqs
        .iter()
        .map(body)
        .find(|b| b["model"] == OR_SIDEKICK)
        .unwrap();
    assert!(side_body.get("cache_control").is_none());

    // The GPT sidekick is offered apply_patch as a function, in place of Edit and Write.
    let tools = offered(&side_body);
    assert!(tools.contains(&"apply_patch".into()), "{tools:?}");
    assert!(
        !tools.contains(&"Edit".into()) && !tools.contains(&"Write".into()),
        "{tools:?}"
    );
    let spec = side_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "apply_patch")
        .unwrap();
    assert_eq!(spec["type"], "function", "{spec:#}");
    assert_eq!(
        spec["function"]["parameters"]["required"],
        json!(["type", "path"]),
        "{spec:#}"
    );
    // Its call went back as an assistant tool call named apply_patch, and its result as a
    // `tool` message for that call.
    let last = reqs
        .iter()
        .map(body)
        .rfind(|b| b["model"] == OR_SIDEKICK)
        .unwrap();
    let msgs = last["messages"].as_array().unwrap();
    let call = msgs
        .iter()
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .find(|c| c["id"] == "p0")
        .unwrap_or_else(|| panic!("{last:#}"));
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "apply_patch");
    let result = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "p0")
        .unwrap_or_else(|| panic!("{last:#}"));
    assert_eq!(result["content"], "Updated a.txt", "{result:#}");

    let e = stderr(&out);
    assert_eq!(
        line_starting(&e, "fusor: sending code to "),
        format!("fusor: sending code to openrouter (lead {OR_LEAD}, sidekick {OR_SIDEKICK})")
    );
    let v = json_out(&out.stdout);
    let by_model = v["fusor"]["cost_by_model"].as_object().unwrap();
    let keys: Vec<&str> = by_model.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            format!("openrouter:{OR_LEAD}"),
            format!("openrouter:{OR_SIDEKICK}")
        ],
        "{v:#}"
    );
    assert!(
        by_model.values().all(|c| decimal(c) > Decimal::ZERO),
        "{v:#}"
    );
    let sum: Decimal = by_model.values().map(decimal).sum();
    assert_eq!(sum, decimal(&v["fusor"]["total_cost_usd"]), "{v:#}");
    let cost = line_starting(&e, "fusor: cost ");
    assert!(
        cost.contains(&format!("lead openrouter:{OR_LEAD} $")),
        "{cost}"
    );
    assert!(
        cost.contains(&format!("sidekick openrouter:{OR_SIDEKICK} $")),
        "{cost}"
    );
}

#[test]
fn openrouter_claude_sidekick_keeps_edit_and_write() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    let side = vec![
        or_call("r0", "Read", json!({"file_path": "a.txt"})),
        or_call(
            "w0",
            "Write",
            json!({"file_path": "a.txt", "content": "fixed\n"}),
        ),
    ];
    env.script_openrouter(openrouter_scripts(
        &brief(&["a.txt"], &[CHECK], false),
        OR_CLAUDE_SIDEKICK,
        side,
    ));
    let out = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env("OPENROUTER_API_KEY", common::OPENROUTER_TEST_KEY)
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .args(["--model", &format!("openrouter:{OR_LEAD}")])
        .args([
            "--sidekick-model",
            &format!("openrouter:{OR_CLAUDE_SIDEKICK}"),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    let side_body = env
        .openrouter_requests()
        .iter()
        .map(body)
        .find(|b| b["model"] == OR_CLAUDE_SIDEKICK)
        .unwrap();
    let tools = offered(&side_body);
    assert!(
        tools.contains(&"Edit".into()) && tools.contains(&"Write".into()),
        "{tools:?}"
    );
    assert!(!tools.contains(&"apply_patch".into()), "{tools:?}");
}

#[test]
fn p_openrouter_model_without_key_exits_2_naming_it() {
    let env = fix_repo();
    let out = env
        .fusor()
        .args(["-p", PROMPT, "--land", "in-place", "--trust"])
        .args(["--model", &format!("openrouter:{OR_LEAD}")])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        stderr(&out).contains("set OPENROUTER_API_KEY to an OpenRouter API key"),
        "{}",
        stderr(&out)
    );
    assert!(env.openrouter_requests().is_empty());
}

/// One tiny delegated run through the real OpenRouter, capped at $0.50: the route tested end
/// to end. Run by hand only: `FUSOR_LIVE_OPENROUTER=1 OPENROUTER_API_KEY=... cargo test -p
/// fusor-code --test delegation -- --ignored live_openrouter_smoke`.
#[test]
#[ignore = "calls the live OpenRouter API; needs FUSOR_LIVE_OPENROUTER=1 and a key"]
fn live_openrouter_smoke() {
    let key = std::env::var("OPENROUTER_API_KEY").unwrap_or_default();
    if std::env::var("FUSOR_LIVE_OPENROUTER").as_deref() != Ok("1") || key.is_empty() {
        eprintln!("skipped: set FUSOR_LIVE_OPENROUTER=1 and OPENROUTER_API_KEY");
        return;
    }
    let env = fix_repo();
    // The real endpoint: no baseUrl override.
    env.write_fusor_settings(json!({"providers": {}}));
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    let out = env
        .fusor()
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env("OPENROUTER_API_KEY", key)
        .args([
            "-p",
            "a.txt says broken. Delegate one task to a sidekick: change a.txt to say fixed, \
             with `sh check.sh` as its acceptance check. Accept it when it passes.",
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
            "--max-budget-usd",
            "0.50",
        ])
        .args(["--model", &format!("openrouter:{OR_LEAD}")])
        .args(["--sidekick-model", &format!("openrouter:{OR_SIDEKICK}")])
        .output()
        .unwrap();
    eprintln!("{}", stderr(&out));
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    assert!(decimal(&v["fusor"]["total_cost_usd"]) <= Decimal::from_str("0.50").unwrap());
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
}

#[test]
fn p_max_level_raises_both_efforts() {
    // Opus with Luna at Max: the lead's requests carry Max's lead effort and the sidekick's
    // carry its sidekick effort, through the OpenAI provider's clamp.
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    env.script(vec![(
        LEAD,
        lead_delegates(&brief(&["a.txt"], &[CHECK], false)),
    )]);
    env.script_openai(openai_sidekick(&[("a.txt", "broken", "fixed")]));
    let out = run_with_openai(&env, "in-place", &["--level", "max"]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let v = json_out(&out.stdout);
    assert_eq!(v["fusor"]["profile"], "opus-luna@2/max", "{v:#}");
    let lead_reqs: Vec<Value> = env.requests().iter().map(body).collect();
    assert!(
        lead_reqs
            .iter()
            .all(|b| b["output_config"]["effort"] == "high"),
        "{lead_reqs:#?}"
    );
    let side_reqs: Vec<Value> = env.openai_requests().iter().map(body).collect();
    assert!(!side_reqs.is_empty());
    assert!(
        side_reqs
            .iter()
            .all(|b| b["reasoning"]["effort"] == "xhigh"),
        "{side_reqs:#?}"
    );
}

// ---- routing advice ----

/// A repo whose `auth/a.txt` says "broken" and whose `check.sh` passes once it says "fixed":
/// the built-in profiles keep `**/auth/**` on the lead.
fn auth_repo() -> Env {
    Env::git(&[
        ("auth/a.txt", "broken\n"),
        ("check.sh", "grep -q fixed auth/a.txt\n"),
    ])
}

#[test]
fn p_lead_follows_routing_advice_and_does_the_work() {
    let env = auth_repo();
    env.permissions(&[&format!("Bash({CHECK})"), "Write"], &[]);
    env.script(vec![(
        LEAD,
        vec![
            plan_add("p1", "fix auth/a.txt"),
            delegate("d1", "s1", &brief(&["auth/a.txt"], &[CHECK], false)),
            tool_call("r1", "Read", json!({"file_path": "auth/a.txt"}), cheap()).into(),
            tool_call(
                "w1",
                "Write",
                json!({"file_path": "auth/a.txt", "content": "fixed\n"}),
                cheap(),
            )
            .into(),
            end("fixed it myself"),
        ],
    )]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    let results = tool_results(&env);
    let (_, is_error, advice) = results.iter().find(|(id, ..)| id == "d1").unwrap();
    assert!(*is_error, "{advice}");
    assert!(advice.contains("routing advice"), "{advice}");
    assert!(advice.contains("auth/a.txt"), "{advice}");
    assert_eq!(user_file(&env, "auth/a.txt").as_deref(), Some("fixed\n"));
    let j = journal(&env);
    assert!(entries(&j, "task_claimed").is_empty(), "{j:#?}");
    assert!(entries(&j, "router_override").is_empty(), "{j:#?}");
    assert!(env.child_dirs().is_empty());
}

#[test]
fn p_lead_overrides_routing_advice_with_a_reason() {
    let env = auth_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    let reason = "a one-word text fix, no auth logic";
    let b = brief(&["auth/a.txt"], &[CHECK], false);
    env.script(vec![
        (
            LEAD,
            vec![
                plan_add("p1", "fix auth/a.txt"),
                tool_call(
                    "d1",
                    "Delegate",
                    json!({"action": "start", "step": "s1", "brief": b, "reason": reason}),
                    cheap(),
                )
                .into(),
                end("waiting"),
                accept("a1", "t1"),
                end("done"),
            ],
        ),
        (SIDEKICK, sidekick(&[("auth/a.txt", "fixed\n")], &[])),
    ]);
    let out = run(&env, "in-place", &[]);
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(user_file(&env, "auth/a.txt").as_deref(), Some("fixed\n"));
    let j = journal(&env);
    let overrides = entries(&j, "router_override");
    assert_eq!(overrides.len(), 1, "{j:#?}");
    assert_eq!(overrides[0]["step"], "s1");
    assert_eq!(overrides[0]["reason"], reason);
    assert!(
        overrides[0]["advice"]
            .as_str()
            .unwrap()
            .contains("auth/a.txt"),
        "{j:#?}"
    );
    assert_eq!(entries(&j, "merged").len(), 1, "{j:#?}");
    let stats = env.fusor().args(["stats", "last"]).output().unwrap();
    let text = String::from_utf8_lossy(&stats.stdout);
    assert!(text.contains("Routing overrides: 1"), "{text}");
}

#[test]
fn a_key_run_keeps_its_bytes() {
    use std::sync::{Mutex, mpsc};
    use wiremock::{Mock, Request, ResponseTemplate, matchers::path};

    let env = Env::git(&[]);
    let mut query = brief(&["README.md"], &[], false);
    query["kind"] = json!("query");
    query["goal"] = json!("What is the greeting?");
    let replies = [
        plan_add("p1", "Read the greeting"),
        tool_call(
            "d1",
            "Delegate",
            json!({"action":"start","step":"s1","brief":query,"private":true}),
            cheap(),
        )
        .into(),
        end("waiting"),
        end("hello"),
    ];
    let lead = Mutex::new(replies.into_iter().enumerate());
    let report = json!({
        "claimed_status": "done", "open_questions": [], "notes": "found it",
        "findings": [{"path":"README.md", "start_line":1, "end_line":1, "quote":"hello"}]
    });
    let side = openai_tool_call("report", "Report", report, openai_usage(100, 10, 5, 1));
    // Deliver the report only after the lead has sent its third request.
    // Otherwise a very fast sidekick could deliver before that turn begins.
    let (sent, waiting) = mpsc::channel();
    let waiting = Mutex::new(waiting);
    env.rt.block_on(async {
        Mock::given(path("/v1/messages"))
            .respond_with(move |_: &Request| {
                let (index, reply) = lead.lock().unwrap().next().unwrap();
                if index == 2 {
                    sent.send(()).unwrap();
                }
                ResponseTemplate::new(200).set_body_raw(reply.body, "text/event-stream")
            })
            .mount(&env.mock)
            .await;
        Mock::given(path("/v1/responses"))
            .respond_with(move |_: &Request| {
                waiting
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap();
                ResponseTemplate::new(200).set_body_raw(side.clone(), "text/event-stream")
            })
            .mount(&env.openai)
            .await;
    });
    let out = key_runs::command(&env, "json")
        .args([
            "-p",
            "Read the greeting",
            "--land",
            "in-place",
            "--model",
            "anthropic:claude-opus-5-5",
            "--sidekick-model",
            "openai:gpt-6-luna",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
    assert_eq!(env.child_dirs().len(), 1);
    assert!(!journal(&env).is_empty());
    key_runs::check(&env, &out, "json");
}

#[cfg(all(feature = "test-rig", debug_assertions))]
mod signin {
    use super::*;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Stdio;

    const ACCESS: &str = "fake-plan-access-7c38";
    const REFRESH: &str = "fake-plan-refresh-7c38";
    const MODEL: &str = "openai:gpt-6-luna";

    #[test]
    fn plan_process_no_record_uses_the_key_despite_unreadable_home_settings() {
        let env = Env::new();
        let script = env.home.path().join("script.json");
        let reply = r#"[false,[{"type":"text","text":"scripted reply"}]]"#;
        fs::write(&script, reply).unwrap();
        let run = || {
            let out = env
                .fusor()
                .env_remove("ANTHROPIC_API_KEY")
                .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
                .env("FUSOR_FAKE_PROVIDER", &script)
                .args(["-p", PROMPT, "--trust", "--no-delegate", "--model", MODEL])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert_eq!(out.stdout, b"scripted reply\n");
            stderr(&out)
        };
        // Verify the scripted provider before removing the loopback endpoint.
        let normal = run();
        assert!(!normal.contains("settings.json"), "{normal}");
        assert!(env.openai_requests().is_empty());
        fs::write(env.fusor_dir().join("settings.json"), "[]").unwrap();
        let broken = run();
        let warning =
            "fusor: warning: could not read ~/.fusor/settings.json. Ignoring its settings.";
        assert_eq!(
            broken.lines().filter(|l| *l == warning).count(),
            1,
            "{broken}"
        );
        assert!(!broken.contains("some config was skipped"), "{broken}");
    }

    fn fake_home(env: &Env) -> Value {
        fs::set_permissions(env.home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let dir = env.fusor_dir();
        fs::write(dir.join("signin-rig"), "").unwrap();
        // Confirm the rig is installed before removing the loopback URL.
        let refused = env
            .fusor()
            .env("FUSOR_RIG_SIGNIN", "unknown")
            .args(["-p", PROMPT, "--trust", "--no-delegate", "--model", MODEL])
            .output()
            .unwrap();
        assert!(stderr(&refused).contains("invalid FUSOR_RIG_SIGNIN"));
        let path = dir.join("settings.json");
        let mut settings = json_out(&fs::read(&path).unwrap());
        settings["providers"]["openai"]
            .as_object_mut()
            .unwrap()
            .remove("baseUrl");
        fs::write(path, settings.to_string()).unwrap();
        let file = dir.join("chatgpt-auth.json");
        let record = json!({
            "version":1, "issuer":"https://auth.openai.com", "state":"signed_in",
            "account":{"sub":"fake-sub","email":null}, "clients":{"fake-sub":"fake-client"},
            "pending_client":null, "plan_usage":true, "notice_shown":false,
            "tokens":{"access_token":ACCESS, "refresh_token":REFRESH,
                "scope":"chatgpt.tokens.use.direct", "expires_at":"2099-01-01T00:00:00Z",
                "earliest_refresh_at":"2099-01-01T00:00:00Z", "refresh_issued_at":"2026-01-01T00:00:00Z"}
        });
        let mut private = fs::OpenOptions::new();
        private.write(true).create_new(true).mode(0o600);
        serde_json::to_writer(private.open(file).unwrap(), &record).unwrap();
        record
    }

    #[test]
    fn print_names_the_unlisted_role_and_keeps_the_other_role_on_the_plan() {
        for role in ["lead", "sidekick"] {
            let env = fix_repo();
            env.write_fusor_settings(json!({"lead":{"model":"opus"},"sidekick":{"model":"luna"}}));
            fake_home(&env);
            let dir = env.repo_path().join(".fusor");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("settings.json"),
                json!({role:{"model":"astra"}}).to_string(),
            )
            .unwrap();
            env.script(vec![(LEAD, vec![end("done")])]);
            let out = env
                .fusor()
                .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
                .env("FUSOR_RIG_SIGNIN", "sidekick-limit")
                .args(["-p", PROMPT, "--trust", "--land", "hold"])
                .output()
                .unwrap();
            let err = stderr(&out);
            assert!(out.status.success(), "{err}");
            assert_eq!(out.stdout, b"done\n");
            let replacement = if role == "lead" {
                "Opus 5.5"
            } else {
                "GPT-6 Luna"
            };
            assert!(err.contains(&format!("GPT-6.3 Astra from .fusor/settings.json is absent from your plan. Using {replacement} from ~/.fusor/settings.json.")),"{err}");
            assert_eq!(
                line_starting(&err, "fusor: Lead "),
                "fusor: Lead      Opus 5.5    ~/.fusor/settings.json  Anthropic API key"
            );
            assert_eq!(
                line_starting(&err, "fusor: Sidekick "),
                "fusor: Sidekick  GPT-6 Luna  ~/.fusor/settings.json  OpenAI ChatGPT plan"
            );
            assert!(env.openai_requests().is_empty());
        }
    }

    fn delegate_once(env: &Env, cancel: bool) {
        env.permissions(&[&format!("Bash({CHECK})")], &[]);
        env.script(vec![(
            LEAD,
            vec![
                plan_add("p1", "the change"),
                delegate("d1", "s1", &brief(&["a.txt"], &[CHECK], false)),
                end("done"),
            ],
        )]);
        // Wait for the pause event in the lead's request, whichever turn carries it.
        if cancel {
            let cancel = tool_call(
                "cancel",
                "Delegate",
                json!({"action":"cancel","task":"t1","reason":"doing it here"}),
                cheap(),
            );
            env.rt.block_on(
                wiremock::Mock::given(wiremock::matchers::body_string_contains("plan_limit"))
                    .respond_with(
                        wiremock::ResponseTemplate::new(200)
                            .set_body_raw(cancel, "text/event-stream"),
                    )
                    .up_to_n_times(1)
                    .with_priority(1)
                    .mount(&env.mock),
            );
        }
    }

    fn run_case(scenario: &str, code: i32, stop: &str) -> Value {
        let env = fix_repo();
        let record = fake_home(&env);
        let mut cmd = env.fusor_std();
        let lead = scenario == "lead-limit";
        if lead {
            cmd.env("OPENAI_API_KEY", common::OPENAI_TEST_KEY);
            cmd.args(["--no-delegate", "--model", MODEL]);
        } else {
            delegate_once(&env, scenario == "cancelled-limit");
            cmd.args(["--land", "hold"]);
        }
        let out = cmd
            .env("FUSOR_RIG_SIGNIN", scenario)
            .stdin(Stdio::null())
            .args(["-p", PROMPT, "--trust", "--output-format", "json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{}", trace(&env, &out));
        let err = stderr(&out);
        let v = json_out(&out.stdout);
        let id = v["session_id"].as_str().unwrap();
        let expected =
            format!("fusor: ChatGPT plan limit reached; {stop}; then fusor --resume {id}.");
        for line in [
            "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.",
            &expected,
        ] {
            assert_eq!(err.lines().filter(|l| *l == line).count(), 1, "{err}");
        }
        assert_eq!(err.matches("ChatGPT plan limit reached").count(), 1);
        assert!(!err.contains("Your dollar budget does not count ChatGPT plan turns."));
        assert!(!err.contains("Signed in with ChatGPT."));
        assert!(!err.contains('?') && !err.contains("not now"));
        assert_eq!(err.contains("--openai-auth"), lead);
        assert_eq!(
            json_out(&fs::read(env.fusor_dir().join("chatgpt-auth.json")).unwrap()),
            record
        );
        assert!(env.openai_requests().is_empty());
        assert!(v["fusor"]["cost_by_model"].get(MODEL).is_none());
        let journal = journal(&env);
        assert!(entries(&journal, "plan_access_answer").is_empty());
        assert_eq!(env.child_dirs().len(), usize::from(!lead));
        let mut captured = format!("{err}{v}{journal:?}{:?}", env.requests_for(LEAD));
        for (dir, _) in env.metas() {
            captured.push_str(&fs::read_to_string(dir.join("log.jsonl")).unwrap());
        }
        for secret in [ACCESS, REFRESH, common::TEST_KEY, common::OPENAI_TEST_KEY] {
            assert!(!captured.contains(secret));
        }
        let dir = if lead {
            env.lead_dir()
        } else {
            env.child_dirs().remove(0)
        };
        let log = read_log(&dir);
        let turns = events(&log, "model_turn");
        let failures = events(&log, "provider_error");
        assert_eq!(turns.len(), usize::from(!lead));
        assert_eq!(failures.len(), 1);
        for event in turns.iter().chain(&failures) {
            assert_eq!(event["billing"], "plan");
        }
        v["fusor"].clone()
    }

    #[test]
    fn plan_process_lead_limit_exits_four() {
        let f = run_case(
            "lead-limit",
            4,
            "the lead is paused. To continue: buy usage at \
            https://chatgpt.com/settings/usage, or pass --openai-auth api-key",
        );
        assert_eq!(
            f["plan_access"],
            json!({"stopped":"plan_limit","tasks":[],"lead":true})
        );
    }

    fn delegated(scenario: &str, code: i32, state: &str) -> Value {
        let f = run_case(
            scenario,
            code,
            &format!(
                "task t1 {state} and the lead is carrying on \
            without the sidekick. To use the sidekick again: buy usage at \
            https://chatgpt.com/settings/usage, or set sidekick.model"
            ),
        );
        assert_eq!(
            f["plan_access"],
            json!({"stopped":"plan_limit","tasks":["t1"]})
        );
        assert_eq!(f["plan_usage"][MODEL]["turns"], 1);
        assert_eq!(f["outcome"]["kind"], "completed");
        f["outcome"]["left"]["paused"].clone()
    }

    #[test]
    fn plan_process_sidekick_pause_exits_seven() {
        let left = delegated("sidekick-limit", 7, "is paused");
        assert_eq!(left[0]["task"], "t1");
        assert_eq!(left[0]["error_class"], "plan_limit");
    }

    #[test]
    fn plan_process_cancelled_pause_keeps_exit_zero() {
        assert_eq!(
            delegated("cancelled-limit", 0, "paused (since cancelled)"),
            json!([])
        );
    }
}

#[test]
fn p_pair_effort_is_resolved_for_each_role_then_clamped_when_sent() {
    for (shared, local, flags, lead, side, level) in [
        (
            json!({"pairEffort":"high","profile":{"level":"max"}}),
            json!({"pairEffort":"low"}),
            &["--effort", "medium"][..],
            "medium",
            "low",
            "max",
        ),
        (
            json!({"pairEffort":"low"}),
            json!({"effortLevel":"high"}),
            &[],
            "high",
            "low",
            "standard",
        ),
        (
            json!({"pairEffort":"max","effortLevel":"low","sidekick":{"model":"openai:gpt-5.5"}}),
            json!({}),
            &["--level", "standard"],
            "max",
            "xhigh",
            "standard",
        ),
    ] {
        let env = fix_repo();
        env.permissions(&[&format!("Bash({CHECK})")], &[]);
        let dir = env.repo_path().join(".fusor");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), shared.to_string()).unwrap();
        fs::write(dir.join("settings.local.json"), local.to_string()).unwrap();
        fs::write(env.fusor_dir().join("prices.json"),json!({"models":{"openai:gpt-5.5":{"base":{"input":"1","output":"1","cache_write_5m":"1","cache_write_1h":"1","cache_read":"1"}}}}).to_string()).unwrap();
        env.script(vec![(
            LEAD,
            lead_delegates(&brief(&["a.txt"], &[CHECK], false)),
        )]);
        env.script_openai(openai_sidekick(&[("a.txt", "broken", "fixed")]));
        let out = run_with_openai(&env, "in-place", flags);
        assert_eq!(out.status.code(), Some(0), "{}", trace(&env, &out));
        let result = json_out(&out.stdout);
        assert!(
            result["fusor"]["profile"]
                .as_str()
                .unwrap()
                .ends_with(level),
            "{result}"
        );
        let requests = env.openai_requests();
        assert!(!requests.is_empty());
        for req in requests {
            assert_eq!(body(&req)["reasoning"]["effort"], side);
        }
        for req in env.requests() {
            assert_eq!(body(&req)["output_config"]["effort"], lead);
        }
        let err = stderr(&out);
        if level == "max" {
            assert!(
                err.contains("pairEffort low comes from .fusor/settings.local.json")
                    && err.contains("profile.level max comes from .fusor/settings.json"),
                "{err}"
            );
            assert!(
                err.contains("Lead      Opus 5.5") && err.contains("Sidekick  GPT-6 Luna"),
                "{err}"
            );
        }
    }
}

#[test]
fn a_carried_lead_effort_never_reaches_the_sidekick() {
    let env = fix_repo();
    let claude = json!({"model":"opus", "effortLevel":"low",
        "permissions":{"allow":[format!("Bash({CHECK})")]}});
    env.write_claude_settings(claude.clone());
    env.script(vec![(
        LEAD,
        lead_delegates(&brief(&["a.txt"], &[CHECK], false)),
    )]);
    env.script_openai(openai_sidekick(&[("a.txt", "broken", "fixed")]));
    let out = run_with_openai(&env, "in-place", &[]);
    assert!(out.status.success(), "{}", trace(&env, &out));
    assert!(!env.openai_requests().is_empty());
    for req in env.openai_requests() {
        assert_eq!(body(&req)["reasoning"]["effort"], "medium");
    }
    for req in env.requests() {
        assert_eq!(body(&req)["output_config"]["effort"], "low");
    }
    assert_eq!(
        fs::read_to_string(env.home.path().join(".claude/settings.json")).unwrap(),
        claude.to_string()
    );
}

fn trusted_critic() -> Env {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    let dir = env.repo_path().join(".fusor");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("settings.json"), r#"{"critic":{"model":"astra"}}"#).unwrap();
    env
}

fn reviewed_edit(env: &Env, extra: &[&str]) -> Output {
    env.fusor()
        .env("OPENAI_API_KEY", common::OPENAI_TEST_KEY)
        .args([
            "-p",
            PROMPT,
            "--trust",
            "--model",
            "opus",
            "--sidekick-model",
            "haiku",
            "--land",
            "in-place",
        ])
        .args(extra)
        .output()
        .unwrap()
}

const REVIEW_ROLES: &str = "fusor: Lead      Opus 5.5       --model               Anthropic API key
fusor: Sidekick  Haiku 5.5      --sidekick-model      Anthropic API key
fusor: Critic    GPT-6.3 Astra  .fusor/settings.json  OpenAI API key
fusor: sending code to anthropic (lead claude-opus-5-5, sidekick claude-haiku-5-5), openai (critic gpt-6.3-astra from .fusor/settings.json, API key)";

// Compare the full scripted requests, allowing only the fresh envelope.
fn comparable_review(request: &Value) -> String {
    let text = request["input"][0]["content"][0]["text"].as_str().unwrap();
    let nonce = text
        .strip_prefix("<untrusted-data id=\"")
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    request.to_string().replace(nonce, "<nonce>")
}

#[test]
fn default_and_explicit_context_include_the_passing_gates_but_no_gate_output() {
    for git in [true, false] {
        let [default, explicit] = [&[][..], &["--critic-depth", "context"]].map(|flags| {
            let env = trusted_critic();
            if !git {
                fs::remove_dir_all(env.repo_path().join(".git")).unwrap();
            }
            fs::write(
                env.repo_path().join("check.sh"),
                "echo gate-only-output\ngrep -q fixed a.txt\n",
            )
            .unwrap();
            check_delegated_advice(env, "text", flags)
        });
        assert_eq!(default, explicit);
    }
}

#[test]
fn p_releases_waiting_as_progress_after_skip_in_every_format() {
    check_skipped_progress(&[], "completed", "done");
}

#[test]
fn p_turn_limit_never_promotes_task_progress_to_a_fallback_answer() {
    check_skipped_progress(
        &["--max-turns", "4"],
        "max_turns",
        "the turn limit was reached",
    );
}

#[test]
fn p_budget_limit_never_promotes_task_progress_to_a_fallback_answer() {
    check_skipped_progress(
        &["--max-budget-usd", "0.01"],
        "budget_reached",
        "the spend limit was reached",
    );
}

fn check_skipped_progress(flags: &[&str], kind: &str, result: &str) {
    let limited = kind != "completed";
    for format in ["text", "json", "stream-json"] {
        let env = trusted_critic();
        let mut query = brief(&["README.md"], &[], false);
        query["kind"] = json!("query");
        query["goal"] = json!("Read the greeting");
        let lead = vec![
            tool_call(
                "skip",
                "TaskReview",
                json!({"action":"skip_critic"}),
                cheap(),
            )
            .into(),
            plan_add("p", "Check the greeting"),
            delegate("d", "s1", &query),
            end("waiting"),
            end("done"),
        ];
        // The report arrives during the end-turn wait. In the budget case
        // it spends the remaining allowance before another lead turn.
        let usage = if kind == "budget_reached" {
            usage(200_000, 0, 0, 5)
        } else {
            cheap()
        };
        let report = tool_call(
            "report",
            "Report",
            json!({
                "claimed_status":"done","findings":[],"open_questions":[],"notes":"greeting checked"
            }),
            usage,
        );
        env.script(vec![
            (LEAD, lead),
            (SIDEKICK, vec![delayed(report, Duration::from_millis(300))]),
        ]);
        let mut args = vec!["--critic-depth", "diff", "--output-format", format];
        args.extend_from_slice(flags);
        let out = reviewed_edit(&env, &args);
        let err = stderr(&out);
        assert_eq!(
            out.status.code(),
            Some(if limited { 5 } else { 0 }),
            "{}",
            trace(&env, &out)
        );
        assert!(
            err.contains("The lead skipped critic review for this request."),
            "{err}"
        );
        assert!(
            !err.contains("The lead did not finish checking the review."),
            "{err}"
        );
        assert!(env.openai_requests().is_empty());
        assert_eq!(env.requests_for(SIDEKICK).len(), 1);
        let log = read_log(&env.lead_dir());
        let released = events(&log, "reply_released");
        assert_eq!(
            released.len(),
            if limited { 1 } else { 2 },
            "{format}: {released:?}"
        );
        assert_eq!(released[0]["text"], "waiting");
        assert_eq!(released[0]["progress"], true);
        assert_eq!(events(&log, "session_ended")[0]["outcome"], kind);
        if !limited {
            assert_eq!(released[1]["text"], "done");
            assert_ne!(released[1]["progress"], true);
            assert!(
                env.requests_for(LEAD)[4]["messages"]
                    .to_string()
                    .contains("greeting checked")
            );
        }
        if format == "text" {
            if limited {
                assert!(out.stdout.is_empty(), "{out:?}");
            } else {
                assert_eq!(out.stdout, b"done\n");
            }
            continue;
        }
        let mut lines: Vec<_> = out
            .stdout
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(json_out)
            .collect();
        let last = lines.pop().unwrap();
        if format == "stream-json" {
            assert_eq!(lines, log);
        } else {
            assert!(lines.is_empty());
        }
        assert_eq!(last["result"], result);
        assert_eq!(last["is_error"], limited);
        assert_eq!(last["fusor"]["outcome"]["kind"], kind);
    }
}

#[test]
fn p_delivers_delegated_advice_before_explicit_acceptance_and_prints_one_answer() {
    check_delegated_advice(trusted_critic(), "text", &["--critic-depth", "diff"]);
    let env = trusted_critic();
    fs::remove_dir_all(env.repo_path().join(".git")).unwrap();
    check_delegated_advice(env, "json", &["--critic-depth", "diff"]);
}

fn check_delegated_advice(env: Env, format: &str, depth: &[&str]) -> String {
    let mut lead = lead_delegates(&brief(&["a.txt"], &[CHECK], false));
    lead.insert(
        4,
        tool_call(
            "skip",
            "TaskReview",
            json!({"action":"skip_critic"}),
            cheap(),
        )
        .into(),
    );
    env.script(vec![
        (LEAD, lead),
        (SIDEKICK, sidekick(&[("a.txt", "fixed\n")], &[])),
    ]);
    let finding = r#"{"findings":[{"path":"a.txt","line":1,"severity":"major","problem":"Check the replacement."}]}"#;
    env.script_openai(vec![
        common::openai_end_turn(finding, openai_usage(5000, 0, 0, 0)).into(),
    ]);
    let out = reviewed_edit(&env, &[depth, &["--output-format", format]].concat());
    assert!(out.status.success(), "{}", trace(&env, &out));
    if format == "text" {
        assert_eq!(out.stdout, b"done\n");
    } else {
        let output = json_out(&out.stdout);
        assert_eq!(output["result"], "done");
        let critic = &output["fusor"]["critic"];
        assert_eq!(critic["attempts"], 1);
        assert_eq!(critic["findings"], 1);
        assert_eq!(critic["cost_usd"], "0.04");
    }
    let err = stderr(&out);
    let notice = "fusor: t1 · Critic found 1 major issue. The lead will check it.";
    assert_eq!(err.matches(notice).count(), 1, "{err}");
    assert!(err.find(REVIEW_ROLES).unwrap() < err.find(notice).unwrap());
    assert!(
        err.contains("The lead skipped critic review for this request."),
        "{err}"
    );
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    let requests = env.openai_requests();
    assert_eq!(requests.len(), 1);
    let request = body(&requests[0]);
    assert_eq!(request["model"], "gpt-6.3-astra");
    let input = request["input"].to_string();
    assert!(
        input.contains("make the change") && input.contains("+fixed"),
        "{input}"
    );
    assert!(
        !input.contains(PROMPT) && !input.contains("/draft") && !input.contains("gate-only-output")
    );
    for item in [CHECK, "/commands/1", "Output withheld", "exit 0"] {
        assert_eq!(
            input.contains(item),
            !depth.contains(&"diff"),
            "{item}: {input}"
        );
    }
    let requests = env.requests_for(LEAD);
    assert_eq!(
        tool_names(&requests[0])
            .iter()
            .filter(|t| *t == "TaskReview")
            .count(),
        1
    );
    let advice = requests[3]["messages"].to_string();
    assert!(
        advice.contains("critic-feedback") && advice.contains("Check the replacement."),
        "{advice}"
    );
    for id in ["a1", "skip"] {
        assert!(
            tool_results(&env)
                .iter()
                .any(|(tool, err, _)| tool == id && !err)
        );
    }
    let log = read_log(&env.lead_dir());
    assert_eq!(events(&log, "critic_requested").len(), 1);
    assert_eq!(
        events(&log, "history_message")
            .iter()
            .filter(|e| e["review"].is_u64())
            .count(),
        1
    );
    assert_eq!(
        events(&log, "reply_released")
            .iter()
            .filter(|e| e["progress"] != true)
            .count(),
        1
    );
    assert_eq!(entries(&journal(&env), "landed").len(), 1);
    comparable_review(&request)
}

#[test]
fn p_returns_takeover_advice_before_gates_and_lands_only_after_the_lead_finishes_again() {
    check_takeover_advice(trusted_critic(), &["--critic-depth", "diff"]);
}

#[test]
fn context_reviews_the_takeover_then_the_leads_draft_separately() {
    for git in [true, false] {
        let [default, explicit] = [&[][..], &["--critic-depth", "context"]].map(|flags| {
            let env = trusted_critic();
            if !git {
                fs::remove_dir_all(env.repo_path().join(".git")).unwrap();
            }
            check_takeover_advice(env, flags)
        });
        assert_eq!(default, explicit);
    }
}

fn check_takeover_advice(env: Env, depth: &[&str]) -> Vec<String> {
    // The sidekick has edited the file but cannot decide whether to keep it.
    // Its blocked report leaves the task's critic round for the takeover.
    let mut worker = sidekick(&[("a.txt", "fixed\n")], &[]);
    *worker.last_mut().unwrap() = tool_call(
        "blocked",
        "Report",
        json!({
            "claimed_status": "blocked", "findings": [],
            "open_questions": ["Keep the edit?"], "notes": "ask the lead"
        }),
        cheap(),
    )
    .into();
    let review = |id: &str, action: &str| {
        tool_call(
            id,
            "TaskReview",
            json!({"action":action,"task":"t1"}),
            cheap(),
        )
        .into()
    };
    let lead = vec![
        plan_add("plan", "repair the file"),
        delegate("start", "s1", &brief(&["a.txt"], &[CHECK], false)),
        end("waiting"),
        review("take", "take_over"),
        review("preview", "finish_takeover"),
        review("finish", "finish_takeover"),
        end("The edit is correct."),
    ];
    env.script(vec![(LEAD, lead), (SIDEKICK, worker)]);
    let finding = r#"{"findings":[{"path":"a.txt","line":1,"severity":"minor","problem":"Check the wording."}]}"#;
    env.script_openai(vec![
        common::openai_end_turn(finding, openai_usage(5000, 0, 0, 0)).into(),
        common::openai_end_turn(r#"{"findings":[]}"#, openai_usage(10, 0, 5, 0)).into(),
    ]);
    let diff = depth.contains(&"diff");
    let out = reviewed_edit(&env, depth);
    assert!(out.status.success(), "{}", trace(&env, &out));
    assert_eq!(out.stdout, b"The edit is correct.\n");
    let requests = env.openai_requests();
    assert_eq!(requests.len(), if diff { 1 } else { 2 });
    if !diff {
        let direct = body(&requests[1])["input"].to_string();
        assert!(
            direct.contains("/draft") && direct.contains("The edit is correct."),
            "{direct}"
        );
        assert!(
            direct.contains(PROMPT) && !direct.contains("+fixed"),
            "{direct}"
        );
    }
    let input = body(&requests[0])["input"].to_string();
    assert!(
        input.contains("make the change") && input.contains("+fixed"),
        "{input}"
    );
    assert!(!input.contains("Keep the edit?") && !input.contains(PROMPT));
    assert!(!input.contains("/draft") && !input.contains(CHECK));
    let results = tool_results(&env);
    let result = |id: &str| {
        results
            .iter()
            .find(|(tool, error, _)| tool == id && !error)
            .unwrap_or_else(|| panic!("missing {id}: {results:?}"))
            .2
            .as_str()
    };
    assert!(result("preview").contains("critic-feedback"));
    assert!(result("preview").contains("Check the wording."));
    assert!(!result("preview").contains("takeover_gates"));
    assert!(result("finish").contains("takeover_gates"));
    let j = journal(&env);
    let first_gate = j.iter().position(|e| e["type"] == "gate_run").unwrap();
    let reviews = entries(&j[..first_gate], "takeover_review");
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0]["paused"], true);
    assert_eq!(reviews[1]["paused"], false);
    assert_eq!(moves_to(&j, 1, "takeover_gates").len(), 1);
    assert_eq!(entries(&j, "landed").len(), 1);
    assert_eq!(user_file(&env, "a.txt").as_deref(), Some("fixed\n"));
    let log = read_log(&env.lead_dir());
    let calls = events(&log, "critic_requested");
    assert_eq!(calls.len(), requests.len());
    assert_eq!(calls[0]["work"], json!({"task":"t1"}));
    assert_eq!(calls[0]["round"], 1);
    let deliveries: Vec<_> = events(&log, "history_message")
        .into_iter()
        .filter(|e| e["review"].is_u64())
        .collect();
    assert_eq!(deliveries.len(), 1);
    assert!(
        deliveries[0]["message"]
            .to_string()
            .contains("Check the wording.")
    );
    requests
        .iter()
        .map(|req| comparable_review(&body(req)))
        .collect()
}

#[test]
fn a_clean_or_skipped_critic_never_checks_or_accepts_a_result_for_the_lead() {
    for skip in [false, true] {
        let env = trusted_critic();
        let mut b = brief(&["a.txt"], &[CHECK], false);
        b["skip_critic"] = json!(skip);
        let mut lead = lead_delegates(&b);
        lead.remove(3); // Leave the result for a person, even after the reminder.
        let worker = sidekick(&[("a.txt", "fixed\n")], &[]);
        let turns = worker.len();
        env.script(vec![(LEAD, lead), (SIDEKICK, worker)]);
        env.script_openai(vec![
            common::openai_end_turn(r#"{"findings":[]}"#, openai_usage(10, 0, 0, 0)).into(),
        ]);
        let out = reviewed_edit(&env, &["--critic-depth", "diff"]);
        assert_eq!(out.status.code(), Some(7), "{}", trace(&env, &out));
        assert_eq!(env.openai_requests().len(), usize::from(!skip));
        let clean = "fusor: t1 · Critic found no issues. Waiting for the lead’s review.";
        assert_eq!(stderr(&out).matches(clean).count(), usize::from(!skip));
        assert_eq!(env.requests_for(SIDEKICK).len(), turns, "no result check");
        let j = journal(&env);
        assert_eq!(moves_to(&j, 1, "parked").len(), 1);
        assert!(moves_to(&j, 1, "merge_queue").is_empty());
        assert!(entries(&j, "merged").is_empty());
        assert_eq!(user_file(&env, "a.txt").as_deref(), Some("broken\n"));
    }
}

#[test]
fn print_resume_discloses_once_before_reopening_and_restarting_a_waiting_sidekick() {
    let env = fix_repo();
    env.permissions(&[&format!("Bash({CHECK})")], &[]);
    // Leave a real private checkout with the sidekick waiting on a reply.
    // Neither provider can finish before we simulate the crash.
    let held = delayed(end_turn("late", cheap()), Duration::from_secs(120));
    let mut lead_script = lead_delegates(&brief(&["a.txt"], &[CHECK], false));
    lead_script.insert(2, held.clone());
    let mut worker = sidekick(&[("a.txt", "fixed\n")], &[]);
    worker.insert(0, held);
    env.script(vec![(LEAD, lead_script), (SIDEKICK, worker)]);
    let mut child = env
        .fusor_std()
        .args(["-p", PROMPT, "--land", "hold", "--trust"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while env.requests_for(SIDEKICK).is_empty() || env.requests_for(LEAD).len() < 3 {
        if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
            let _ = child.kill();
            panic!(
                "task never started: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let lead = env.lead_dir();
    let name = lead.file_name().unwrap().to_str().unwrap();
    let resume = || run(&env, "hold", &["--resume", name]);
    let disclosure = |err: &str| {
        let mut offset = 0;
        for prefix in [
            "fusor: Lead ",
            "fusor: Sidekick ",
            "fusor: Critic    None",
            "fusor: sending code to ",
        ] {
            assert_eq!(err.matches(prefix).count(), 1, "{err}");
            let pos = err.find(prefix).unwrap();
            assert!(pos >= offset, "{err}");
            offset = pos;
        }
        offset
    };
    // Reopening is the first step that can grant the supervisor this task.
    // Hold the lock so the test can observe the ordering without a race.
    let store = fusor_store::SessionStore::open(&env.fusor_dir()).unwrap();
    let lock = store.lock_session(&name.parse().unwrap()).unwrap().unwrap();
    let blocked = resume();
    let err = stderr(&blocked);
    assert!(!blocked.status.success());
    assert!(
        disclosure(&err) < err.find("open elsewhere").unwrap(),
        "{err}"
    );
    drop(lock);
    let before = env.requests_for(SIDEKICK).len();
    let out = resume();
    let err = stderr(&out);
    disclosure(&err);
    assert!(
        journal(&env).iter().any(|r| r["event"] == "Restart"),
        "{}",
        trace(&env, &out)
    );
    assert!(
        env.requests_for(SIDEKICK).len() > before,
        "{}",
        trace(&env, &out)
    );
    assert_eq!(json_out(&out.stdout)["session_id"], name);
}
