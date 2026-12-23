//! `fusor-eval compare`, driven through its binary with a stub script standing in for
//! `fusor`. No test calls a model.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
const ANTHROPIC_KEY: &str = "sk-ant-eval-test-7d2c";
const OPENAI_KEY: &str = "sk-openai-eval-test";

fn stub() -> String {
    format!("{FIXTURES}/stub-fusor.sh")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A lead-only and a delegated arm, both run by the stub.
fn arms() -> Value {
    json!({
        "primary_metric": "cost_usd",
        "arms": [
            {"name": "lead-only", "fusor_bin": stub(), "container_fusor_bin": stub(),
             "delegate": false, "model": "claude-opus-5-5", "effort": "medium"},
            {"name": "delegated", "fusor_bin": stub(), "container_fusor_bin": stub(),
             "delegate": true, "model": "claude-opus-5-5",
             "sidekick_model": "openai:gpt-6-luna", "level": "standard"},
        ],
    })
}

/// A task repo, a manifest, a permission profile, an arms file and the output directory.
struct Harness {
    root: TempDir,
    base: String,
}

impl Harness {
    fn new(tasks: &[&str], arms: &Value) -> Self {
        let root = TempDir::new().unwrap();
        let repo = root.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("src.txt"), "broken\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let lines: String = tasks
            .iter()
            .map(|id| {
                let task = json!({
                    "id": id, "source": "test", "licence": "Apache-2.0", "runtime": "local",
                    "repo": "repo", "commit": base, "prompt": format!("fix {id}"), "setup": [],
                    // Exactly one run's edit: a clone shared between runs would hold more.
                    "acceptance": [{"command": "test \"$(grep -c fixed src.txt)\" = 1",
                                    "timeout_s": 30}],
                });
                format!("{task}\n")
            })
            .collect();
        fs::write(root.path().join("tasks.jsonl"), lines).unwrap();
        fs::write(root.path().join("profile.json"), "{}").unwrap();
        fs::write(root.path().join("arms.json"), arms.to_string()).unwrap();
        Self { root, base }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    /// `fusor-eval compare` with no ceiling given.
    fn command(&self, extra: &[&str], env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fusor-eval"));
        cmd.arg("compare");
        for (flag, file) in [
            ("--arms", "arms.json"),
            ("--tasks", "tasks.jsonl"),
            ("--permissions", "profile.json"),
            ("--out", "out"),
        ] {
            cmd.arg(flag).arg(self.path(file));
        }
        cmd.args(extra)
            .env("ANTHROPIC_API_KEY", ANTHROPIC_KEY)
            .env("OPENAI_API_KEY", OPENAI_KEY)
            .env("OPENROUTER_API_KEY", "sk-or-eval-test")
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("FUSOR_HOME", self.path("fusor-home"))
            .env("STUB_RECORD", self.path("record"))
            .env("STUB_EDIT", "src.txt")
            .envs(env.iter().copied());
        cmd
    }

    fn compare(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let args = [&["--run-budget-usd", "1000"], extra].concat();
        self.command(&args, env).output().unwrap()
    }

    /// Runs a comparison that must be refused before anything starts; returns its message.
    fn refused(&self, env: &[(&str, &str)]) -> String {
        let out = self.compare(&[], env);
        assert!(!out.status.success(), "{out:?}");
        assert!(!self.path("record").exists(), "an agent started");
        assert!(!self.path("out").exists(), "an output directory was made");
        String::from_utf8(out.stderr).unwrap()
    }

    fn rows(&self, arm: &str) -> Vec<Value> {
        fs::read_to_string(self.path("out").join(arm).join("results.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn json(&self, p: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.path("out").join(p)).unwrap()).unwrap()
    }

    /// The arguments of every agent launched, in order.
    fn launches(&self) -> Vec<Vec<String>> {
        (1..)
            .map_while(|n| fs::read_to_string(self.path(&format!("record/args-{n}"))).ok())
            .map(|s| s.lines().map(str::to_owned).collect())
            .collect()
    }

    /// Each launch as its prompt and whether it was delegated.
    fn order(&self) -> Vec<(String, bool)> {
        self.launches()
            .into_iter()
            .map(|a| (a[0].clone(), a.contains(&"--sidekick-model".to_owned())))
            .collect()
    }
}

fn ok(out: &Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn each_arm_gets_its_own_launch_flags_and_keys() {
    let h = Harness::new(&["t1"], &arms());
    ok(&h.compare(&["--repeats", "1"], &[]));

    let launches = h.launches();
    assert_eq!(launches.len(), 2);
    let delegated = launches
        .iter()
        .position(|a| a.contains(&"--sidekick-model".to_owned()))
        .unwrap();
    let common = ["--print=fix t1", "--trust", "--output-format", "json"];
    let budget = ["--max-budget-usd", "10.00", "--critic-model", "none"];
    let lead = [
        &common[..],
        &["--model", "claude-opus-5-5", "--effort", "medium"],
        &budget,
        &["--no-delegate"],
    ]
    .concat();
    let pair = [
        &common[..1],
        &["--land", "in-place"],
        &common[1..],
        &["--model", "claude-opus-5-5"],
        &budget,
        &[
            "--sidekick-model",
            "openai:gpt-6-luna",
            "--level",
            "standard",
        ],
    ]
    .concat();
    assert_eq!(launches[1 - delegated], lead);
    assert_eq!(launches[delegated], pair);

    // Each arm gets the keys of the models it names, and no others.
    let env = |i: usize| fs::read_to_string(h.path(&format!("record/env-{}", i + 1))).unwrap();
    let (lead_env, pair_env) = (env(1 - delegated), env(delegated));
    assert!(lead_env.contains(ANTHROPIC_KEY));
    assert!(!lead_env.contains("OPENAI_API_KEY"));
    assert!(pair_env.contains(ANTHROPIC_KEY) && pair_env.contains(OPENAI_KEY));
    assert!(!pair_env.contains("OPENROUTER_API_KEY"));
}

#[test]
fn each_arm_writes_its_own_rows_and_summary() {
    let h = Harness::new(&["t1"], &arms());
    ok(&h.compare(&["--repeats", "1"], &[]));

    let lead = &h.rows("lead-only")[0];
    assert_eq!(lead["arm"], "lead-only");
    assert_eq!(lead["resolved"], true);
    assert_eq!(lead["cost_usd"], 0.25);
    assert_eq!(lead["effort"], "medium");
    assert!(lead.get("sidekick_model").is_none(), "{lead}");
    let pair = &h.rows("delegated")[0];
    assert_eq!(pair["arm"], "delegated");
    assert_eq!(pair["sidekick_model"], "openai:gpt-6-luna");
    assert_eq!(pair["level"], "standard");
    // The level sets it, so the runner does not know it.
    assert_eq!(pair["effort"], Value::Null);
    for arm in ["lead-only", "delegated"] {
        let s = h.json(&format!("{arm}/summary.json"));
        assert_eq!(s["arm"], arm);
        assert_eq!(s["n"], 1);
        assert_eq!(s["stopped"], Value::Null);
    }
}

#[test]
fn an_arms_file_without_a_primary_metric_is_refused() {
    let mut a = arms();
    a.as_object_mut().unwrap().remove("primary_metric");
    let err = Harness::new(&["t1"], &a).refused(&[]);
    assert!(err.contains("primary_metric"), "{err}");
}

#[test]
fn a_primary_metric_that_rows_do_not_record_is_refused() {
    let mut a = arms();
    a["primary_metric"] = json!("wasted_spend_usd");
    let err = Harness::new(&["t1"], &a).refused(&[]);
    assert!(err.contains("wasted_spend_usd"), "{err}");
}

#[test]
fn repeats_run_every_task_in_every_arm_side_by_side() {
    let h = Harness::new(&["t1", "t2"], &arms());
    ok(&h.compare(&["--repeats", "3", "--seed", "7"], &[]));

    for arm in ["lead-only", "delegated"] {
        let rows = h.rows(arm);
        let got: Vec<(u64, &str)> = rows
            .iter()
            .map(|r| (r["repeat"].as_u64().unwrap(), r["id"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                (1, "t1"),
                (1, "t2"),
                (2, "t1"),
                (2, "t2"),
                (3, "t1"),
                (3, "t2")
            ]
        );
        assert!(rows.iter().all(|r| r["resolved"] == true), "{rows:?}");
        for repeat in 1..=3 {
            let log = format!("out/{arm}/repeat-{repeat}/logs/t2/agent.stdout");
            assert!(h.path(&log).exists(), "{log}");
        }
    }
    // For each task, the arms run one after another.
    let order = h.order();
    assert_eq!(order.len(), 12);
    for pair in order.chunks(2) {
        assert_eq!(pair[0].0, pair[1].0);
        assert_ne!(pair[0].1, pair[1].1);
    }
    // Neither arm always goes first.
    let firsts: Vec<bool> = order.chunks(2).map(|p| p[0].1).collect();
    assert!(
        firsts.contains(&true) && firsts.contains(&false),
        "{firsts:?}"
    );

    // The seed fixes the order, and the run records what it was run with.
    let again = Harness::new(&["t1", "t2"], &arms());
    ok(&again.compare(&["--repeats", "3", "--seed", "7"], &[]));
    assert_eq!(again.order(), order);
    let record = h.json("arms.json");
    assert_eq!(record["primary_metric"], "cost_usd");
    assert_eq!(record["seed"], 7);
    assert_eq!(record["repeats"], 3);
    assert_eq!(record["tasks"], json!(["t1", "t2"]));
    assert_eq!(record["tasks_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(record["arms"][1]["sidekick_model"], "openai:gpt-6-luna");
}

#[test]
fn a_comparison_needs_a_ceiling() {
    let h = Harness::new(&["t1"], &arms());
    let out = h.command(&[], &[]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("--run-budget-usd"), "{err}");
    assert!(!h.path("record").exists());
}

/// The number of agents launched under a $4 ceiling and a $2 task budget.
fn launched_under_ceiling(cost: &str) -> usize {
    let h = Harness::new(&["t1", "t2"], &arms());
    let args = ["--run-budget-usd", "4", "--task-budget-usd", "2"];
    let out = h.command(&args, &[("STUB_COST", cost)]).output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    for arm in ["lead-only", "delegated"] {
        let s = h.json(&format!("{arm}/summary.json"));
        assert_eq!(s["stopped"], "run_budget");
    }
    let n = h.launches().len();
    assert_eq!(h.rows("lead-only").len() + h.rows("delegated").len(), n);
    n
}

#[test]
fn a_run_stops_before_a_task_could_pass_the_ceiling() {
    assert_eq!(launched_under_ceiling("1"), 3);
}

#[test]
fn an_unknown_cost_counts_as_a_full_task_budget() {
    assert_eq!(launched_under_ceiling("null"), 2);
}

#[test]
fn a_run_that_left_work_for_a_person_is_unresolved() {
    let h = Harness::new(&["t1"], &arms());
    ok(&h.compare(&["--repeats", "1"], &[("STUB_NEEDS_YOU", "true")]));
    let row = &h.rows("delegated")[0];
    assert_eq!(row["needs_you"], true);
    assert_eq!(row["resolved"], false);
}

#[test]
fn arms_that_cannot_be_launched_as_written_are_refused() {
    type Change = fn(&mut Value);
    let cases: [(Change, &str); 8] = [
        (
            |a| {
                drop(
                    a["arms"][1]
                        .as_object_mut()
                        .unwrap()
                        .remove("sidekick_model"),
                )
            },
            "sidekick_model",
        ),
        (
            |a| drop(a["arms"][1].as_object_mut().unwrap().remove("level")),
            "level",
        ),
        (|a| a["arms"][1]["effort"] = json!("high"), "effort"),
        (
            |a| a["arms"][0]["sidekick_model"] = json!("claude-haiku-5-5"),
            "sidekick_model",
        ),
        (
            |a| drop(a["arms"][0].as_object_mut().unwrap().remove("effort")),
            "effort",
        ),
        (|a| a["arms"][1]["name"] = json!("Lead-Only"), "Lead-Only"),
        (|a| a["arms"][1]["name"] = json!("../x"), "../x"),
        (
            |a| drop(a["arms"].as_array_mut().unwrap().pop()),
            "two arms",
        ),
    ];
    for (change, want) in cases {
        let mut a = arms();
        change(&mut a);
        let err = Harness::new(&["t1"], &a).refused(&[]);
        assert!(err.contains(want), "{want}: {err}");
    }
}

#[test]
fn a_missing_provider_key_is_refused() {
    let err = Harness::new(&["t1"], &arms()).refused(&[("OPENAI_API_KEY", "")]);
    assert!(
        err.contains("OPENAI_API_KEY") && err.contains("delegated"),
        "{err}"
    );
}

#[test]
fn a_binary_path_is_relative_to_the_arms_file() {
    let mut a = arms();
    a["arms"][0]["fusor_bin"] = json!("bin/fusor");
    let h = Harness::new(&["t1"], &a);
    fs::create_dir(h.path("bin")).unwrap();
    fs::copy(stub(), h.path("bin/fusor")).unwrap();
    ok(&h.compare(&["--repeats", "1"], &[]));
    assert_eq!(h.rows("lead-only")[0]["resolved"], true);
    // The record keeps the path as written, not this machine's.
    assert_eq!(h.json("arms.json")["arms"][0]["fusor_bin"], "bin/fusor");
}

#[test]
fn swebench_tasks_are_graded_for_each_arm_and_repeat() {
    let h = Harness::new(&[], &arms());
    let task = json!({"id": "repo__repo-1", "source": "SWE-bench Verified", "licence": "MIT",
        "runtime": {"swebench": {"dataset": "SWE-bench/SWE-bench_Verified",
                                 "instance_id": "repo__repo-1", "image": "img:latest"}}});
    fs::write(h.path("tasks.jsonl"), task.to_string()).unwrap();
    let row = json!({"instance_id": "repo__repo-1", "repo": "repo/repo", "base_commit": h.base,
        "problem_statement": "src.txt says broken", "hints_text": "", "test_patch": "",
        "patch": ""});
    fs::write(h.path("rows.jsonl"), format!("{row}\n")).unwrap();
    fs::create_dir(h.path("docker")).unwrap();
    let path = format!("{FIXTURES}/bin:{}", std::env::var("PATH").unwrap());
    ok(&h.compare(
        &["--repeats", "2"],
        &[
            ("PATH", &path),
            ("STUB_DOCKER_ROOT", h.path("docker").to_str().unwrap()),
            ("STUB_TESTBED", h.path("repo").to_str().unwrap()),
            ("STUB_ROWS", h.path("rows.jsonl").to_str().unwrap()),
            ("STUB_RESOLVED_IDS", "repo__repo-1"),
        ],
    ));
    for arm in ["lead-only", "delegated"] {
        let rows = h.rows(arm);
        assert_eq!(rows.len(), 2);
        for r in rows {
            assert_eq!(r["resolved"], true, "{r}");
            assert_eq!(r["error_class"], Value::Null, "{r}");
        }
        for repeat in ["repeat-1", "repeat-2"] {
            let p = h
                .path("out")
                .join(arm)
                .join(repeat)
                .join("predictions.jsonl");
            assert_eq!(fs::read_to_string(p).unwrap().lines().count(), 1);
        }
    }
}
