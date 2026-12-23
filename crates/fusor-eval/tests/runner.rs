//! The eval runner, driven through its binary for local tasks and through the library for
//! SWE-bench tasks, with a stub script standing in for `fusor`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use fusor_eval::manifest::{TaskKind, parse_manifest};
use fusor_eval::results::{ResultRow, apply_swebench_report, summarize};
use fusor_eval::runner::{AgentSpec, LocalTestbed, Testbed};
use fusor_eval::runner::{Exit, logged_spend, run_timed};
use fusor_eval::swebench;
use fusor_protocol::{
    BlobRef, CacheIntent, CacheTier, ContentBlock, Effort, LogEvent, Message, ModelRef, ProviderId,
    RequestMeta, Role, SessionMeta, StopReason, Timestamp, Usage,
};
use fusor_store::{LogRecord, SCHEMA_VERSION, SessionStore};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const STUB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stub-fusor.sh");
const REPORT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/swebench-report.json"
);
const TEST_KEY: &str = "sk-ant-eval-test-7d2c";

/// Runs git in `dir` with a fixed identity and no signing.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A git repository whose one commit holds `src.txt` ("broken"); returns it and the commit.
fn fixture_repo() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("src.txt"), "broken\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "base"]);
    let sha = git(dir.path(), &["rev-parse", "HEAD"]);
    (dir, sha)
}

/// A temporary directory holding a manifest, a permission profile, the stub's record and
/// the run's output directory.
struct Harness {
    root: TempDir,
}

impl Harness {
    fn new(lines: &[Value]) -> Self {
        let root = TempDir::new().unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(root.path().join("tasks.jsonl"), text).unwrap();
        fs::write(root.path().join("profile.json"), profile()).unwrap();
        Self { root }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn record(&self) -> PathBuf {
        self.path("record")
    }

    fn out(&self) -> PathBuf {
        self.path("out")
    }

    /// Runs `fusor-eval run` with the stub as `fusor` and `stub_env` added.
    fn run(&self, extra: &[&str], stub_env: &[(&str, &str)]) -> Output {
        let out = self.command(extra, stub_env).output().unwrap();
        assert!(out.status.success(), "fusor-eval failed: {out:?}");
        out
    }

    /// The `fusor-eval run` command `run` runs.
    fn command(&self, extra: &[&str], stub_env: &[(&str, &str)]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fusor-eval"));
        cmd.args(["run", "--tasks"])
            .arg(self.path("tasks.jsonl"))
            .args(["--arm", "lead-only", "--permissions"])
            .arg(self.path("profile.json"))
            .arg("--out")
            .arg(self.out())
            .arg("--fusor-bin")
            .arg(STUB)
            .args(extra)
            .env("ANTHROPIC_API_KEY", TEST_KEY)
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("FUSOR_HOME", self.path("fusor-home"))
            .env_remove("ANTHROPIC_DEFAULT_FABLE_MODEL")
            .env("OPENAI_API_KEY", "sk-openai-eval-test")
            .env("STUB_RECORD", self.record());
        for (k, v) in stub_env {
            cmd.env(k, v);
        }
        cmd
    }

    fn rows(&self) -> Vec<Value> {
        fs::read_to_string(self.out().join("results.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn summary(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.out().join("summary.json")).unwrap()).unwrap()
    }

    fn recorded(&self, name: &str) -> String {
        fs::read_to_string(self.record().join(name)).unwrap()
    }
}

/// A permission profile pointing the provider at a closed local port.
fn profile() -> String {
    json!({
        "providers": {"anthropic": {"baseUrl": "http://127.0.0.1:9"}},
        "permissions": {"defaultMode": "acceptEdits", "allow": ["Bash(cargo test *)"]},
    })
    .to_string()
}

fn local_task(id: &str, repo: &Path, commit: &str, acceptance: &[&str]) -> Value {
    json!({
        "id": id,
        "source": "test",
        "licence": "Apache-2.0",
        "runtime": "local",
        "repo": repo,
        "commit": commit,
        "prompt": "fix src.txt",
        "setup": ["touch setup-ran"],
        "acceptance": acceptance
            .iter()
            .map(|c| json!({"command": c, "timeout_s": 30}))
            .collect::<Vec<_>>(),
    })
}

#[test]
fn local_manifest_rejects_task_without_acceptance() {
    let mut task = local_task("t1", Path::new("/r"), "abc", &["true"]);
    task.as_object_mut().unwrap().remove("acceptance");
    let err = parse_manifest(&task.to_string(), Path::new("/")).unwrap_err();
    assert!(err.to_string().contains("acceptance"), "{err}");

    let empty = local_task("t1", Path::new("/r"), "abc", &[]);
    let err = parse_manifest(&empty.to_string(), Path::new("/")).unwrap_err();
    assert!(err.to_string().contains("acceptance"), "{err}");

    let ok = local_task("t1", Path::new("/r"), "abc", &["true"]);
    let tasks = parse_manifest(&ok.to_string(), Path::new("/")).unwrap();
    assert!(matches!(tasks[0].kind, TaskKind::Local(_)));
}

#[test]
fn resolved_when_all_acceptance_commands_pass() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[
        local_task(
            "passes",
            repo.path(),
            &sha,
            &[
                "grep -q fixed src.txt",
                "test -e setup-ran",
                // Acceptance runs with the scrubbed environment.
                r#"test -z "${ANTHROPIC_API_KEY:-}""#,
            ],
        ),
        local_task(
            "fails",
            repo.path(),
            &sha,
            &["grep -q fixed src.txt", "false"],
        ),
    ]);
    h.run(&[], &[("STUB_EDIT", "src.txt")]);

    let rows = h.rows();
    assert_eq!(rows.len(), 2);
    let (a, b) = (&rows[0], &rows[1]);
    assert_eq!(a["id"], "passes");
    assert_eq!(a["arm"], "lead-only");
    assert_eq!(a["resolved"], true);
    assert_eq!(a["exit_code"], 0);
    assert_eq!(a["cost_usd"], 0.25);
    assert_eq!(a["num_turns"], 3);
    assert_eq!(a["usage_by_model"]["claude-opus-5-5"]["input_tokens"], 10);
    assert_eq!(a["model"], "claude-opus-5-5");
    assert_eq!(a["effort"], "medium");
    assert_eq!(a["fusor_version"], "0.0.0-stub");
    assert_eq!(a["fusor_git_sha"], "stubsha1");
    assert_eq!(a["error_class"], Value::Null);
    assert_eq!(a["takeover_rate"], Value::Null);
    assert_eq!(a["delegation_share"], Value::Null);
    assert!(a["wall_clock_s"].as_f64().unwrap() >= 0.0);
    assert_eq!(b["id"], "fails");
    assert_eq!(b["resolved"], false);

    // The agent's command line.
    let args: Vec<String> = h.recorded("args").lines().map(str::to_owned).collect();
    assert_eq!(
        args,
        [
            "--print=fix src.txt",
            "--land",
            "in-place",
            "--trust",
            "--output-format",
            "json",
            "--model",
            "claude-opus-5-5",
            "--effort",
            "medium",
            "--max-budget-usd",
            "10.00",
            // The lead-only arm runs the lead alone.
            "--no-delegate",
        ]
    );
    // Of the provider keys, only the Anthropic key reaches the agent.
    let env = h.recorded("env");
    // The tasks root sits beside the agent's Fusor home, outside the task repo.
    let var = |name: &str| {
        env.lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("{name} is not set: {env}"))
    };
    assert_eq!(var("FUSOR_TASKS_DIR").parent(), var("FUSOR_HOME").parent());
    assert_eq!(a["approve_exec_config"], false);
    assert_eq!(a["delegation"], Value::Null);
    assert!(
        env.lines()
            .any(|l| l == format!("ANTHROPIC_API_KEY={TEST_KEY}"))
    );
    assert!(!env.contains("OPENAI_API_KEY"), "{env}");
    assert!(env.lines().any(|l| l.starts_with("FUSOR_HOME=")));
}

#[test]
fn model_alias_is_resolved_before_the_agent_sees_it() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    h.run(&["--model", "fable"], &[]);
    let args = h.recorded("args");
    assert!(args.lines().any(|l| l == "claude-fable-5-2"), "{args}");
    assert_eq!(h.rows()[0]["model"], "claude-fable-5-2");
}

#[test]
fn eval_keeps_the_provider_when_passing_a_resolved_alias_to_the_agent() {
    let (repo, sha) = fixture_repo();
    for (name, expected) in [
        ("astra", "openai:gpt-6.3-astra"),
        ("openai:astra", "openai:gpt-6.3-astra"),
        ("fable", "anthropic:astra"),
    ] {
        let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
        h.run(
            &["--model", name],
            &[("ANTHROPIC_DEFAULT_FABLE_MODEL", "astra")],
        );
        let args = h.recorded("args");
        assert!(args.lines().any(|l| l == expected), "{args}");
        assert_eq!(h.rows()[0]["model"], expected);
    }
}

#[test]
fn eval_alias_overrides_follow_user_settings_then_process_env() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    fs::create_dir_all(h.path("claude")).unwrap();
    fs::write(
        h.path("claude/settings.json"),
        r#"{"env": {"ANTHROPIC_DEFAULT_FABLE_MODEL": "claude-opus-5-5"}}"#,
    )
    .unwrap();
    fs::create_dir_all(h.path("fusor-home")).unwrap();
    fs::write(
        h.path("fusor-home/settings.json"),
        r#"{"modelAliases":{"fable":"claude-fable-5-1"}}"#,
    )
    .unwrap();
    h.run(
        &["--model", "fable"],
        &[("ANTHROPIC_DEFAULT_FABLE_MODEL", "claude-haiku-5-5")],
    );
    assert_eq!(h.rows()[0]["model"], "claude-fable-5-1");
}

#[test]
fn eval_opusplan_runs_the_default_and_says_so() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    let out = h.run(&["--model", "opusplan"], &[]);
    assert_eq!(h.rows()[0]["model"], "claude-opus-5-5");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "opusplan (plan-mode model switching) is not supported yet; using claude-opus-5-5"
        ),
        "{stderr}"
    );
}

#[test]
fn eval_override_set_to_an_alias_exits_2() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    let out = h
        .command(
            &["--model", "fable"],
            &[("ANTHROPIC_DEFAULT_FABLE_MODEL", "opus")],
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("ANTHROPIC_DEFAULT_FABLE_MODEL is set to the alias `opus`"),
        "{out:?}"
    );
}

#[test]
fn acceptance_files_appear_only_after_the_agent_exits() {
    let (repo, sha) = fixture_repo();
    let mut task = local_task("t1", repo.path(), &sha, &["sh tests/check.sh"]);
    task["acceptance_files"] = json!([{"path": "tests/check.sh", "from": "check.sh"}]);
    let h = Harness::new(&[task]);
    fs::write(h.path("check.sh"), "grep -q fixed src.txt\n").unwrap();
    h.run(
        &[],
        &[
            ("STUB_EDIT", "src.txt"),
            ("STUB_FAIL_IF_EXISTS", "tests/check.sh"),
        ],
    );

    assert!(!h.record().join("saw-acceptance-file").exists());
    let rows = h.rows();
    assert_eq!(rows[0]["resolved"], true, "{rows:?}");
}

/// The permissions hash as evals/README.md defines it: each part's label and newline, then
/// `absent` and a newline, or the byte length, a newline, the bytes and a newline.
fn permissions_hash(profile: &[u8], repo: [Option<&[u8]>; 4]) -> String {
    let mut h = Sha256::new();
    let labels = [
        "profile",
        ".fusor/settings.local.json",
        ".claude/settings.local.json",
        ".fusor/settings.json",
        ".claude/settings.json",
    ];
    for (label, part) in labels.iter().zip([Some(profile)].into_iter().chain(repo)) {
        h.update(format!("{label}\n"));
        match part {
            None => h.update("absent\n"),
            Some(b) => {
                h.update(format!("{}\n", b.len()));
                h.update(b);
                h.update("\n");
            }
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn permission_profile_hash_is_recorded() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    h.run(&[], &[]);

    let bytes = fs::read(h.path("profile.json")).unwrap();
    let want = permissions_hash(&bytes, [None; 4]);
    assert_eq!(h.rows()[0]["permissions_sha256"], want);
    // The agent's user-level settings are the profile, byte for byte.
    assert_eq!(fs::read(h.record().join("settings.json")).unwrap(), bytes);
}

#[test]
fn permissions_hash_covers_the_task_repos_project_settings() {
    let (repo, _) = fixture_repo();
    let project = br#"{"permissions":{"allow":["Bash(curl *)"]}}"#;
    fs::create_dir(repo.path().join(".claude")).unwrap();
    fs::write(repo.path().join(".claude/settings.json"), project).unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "-qm", "settings"]);
    let sha = git(repo.path(), &["rev-parse", "HEAD"]);
    let mut task = local_task("t1", repo.path(), &sha, &["true"]);
    // Setup may write settings too: the hash is taken after it, as the agent starts.
    task["setup"] = json!([
        "mkdir -p .fusor && printf '{}' > .fusor/settings.json && printf '{ }' > .fusor/settings.local.json"
    ]);
    let h = Harness::new(&[task]);
    h.run(&[], &[]);

    let bytes = fs::read(h.path("profile.json")).unwrap();
    let want = permissions_hash(&bytes, [Some(b"{ }"), None, Some(b"{}"), Some(project)]);
    assert_eq!(h.rows()[0]["permissions_sha256"], want);
    assert_ne!(want, permissions_hash(&bytes, [None; 4]));
}

#[test]
fn scratch_clones_are_removed_after_each_task() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[
        local_task("t1", repo.path(), &sha, &["true"]),
        local_task("t2", repo.path(), &sha, &["true"]),
    ]);
    h.run(&[], &[]);

    let cwds = h.recorded("cwds");
    let cwds: Vec<&str> = cwds.lines().collect();
    assert_eq!(cwds.len(), 2);
    assert_ne!(cwds[0], cwds[1]);
    for dir in &cwds {
        assert!(!Path::new(dir).exists(), "{dir} was left behind");
    }
    let home = h
        .recorded("env")
        .lines()
        .find_map(|l| l.strip_prefix("FUSOR_HOME=").map(str::to_owned))
        .unwrap();
    assert!(!Path::new(&home).exists(), "{home} was left behind");
    // The logs stay.
    for id in ["t1", "t2"] {
        let logs = h.out().join("logs").join(id);
        assert!(logs.join("agent.stdout").is_file());
        assert!(logs.join("setup.log").is_file());
        assert!(logs.join("acceptance.log").is_file());
    }
}

fn row(id: &str, resolved: bool, cost: Option<&str>, wall: f64) -> ResultRow {
    let mut r = ResultRow::new(id, "lead-only");
    r.resolved = resolved;
    r.cost_usd = cost.map(|c| c.parse::<Decimal>().unwrap());
    r.wall_clock_s = Some(wall);
    r
}

#[test]
fn golden_summary_timestamp_truncates_to_seconds() {
    let as_of = "2024-02-29T23:59:59.999999999Z".parse().unwrap();
    let rows = [row("a", true, Some("0.25"), 10.0)];
    let summary = summarize("lead-only", &rows, as_of);
    assert_eq!(
        summary.to_string(),
        concat!(
            r#"{"arm":"lead-only","n":1,"resolved":1,"resolve_rate":1.0,"#,
            r#""total_cost_usd":0.25,"mean_cost_usd":0.25,"median_wall_clock_s":10.0,"#,
            r#""as_of":"2024-02-29T23:59:59Z","note":"small sample: shows large problems,"#,
            r#" not small differences"}"#,
        ),
    );
}

#[test]
fn summary_counts_and_rates() {
    let as_of = "2026-11-09T12:00:00Z".parse().unwrap();
    let rows = [
        row("a", true, Some("0.10"), 10.0),
        row("b", false, Some("0.20"), 30.0),
        row("c", true, Some("0.30"), 20.0),
        row("d", true, Some("0.40"), 40.0),
    ];
    let s = summarize("lead-only", &rows, as_of);
    assert_eq!(s["arm"], "lead-only");
    assert_eq!(s["n"], 4);
    assert_eq!(s["resolved"], 3);
    assert_eq!(s["resolve_rate"], 0.75);
    assert_eq!(s["total_cost_usd"], 1.0);
    assert_eq!(s["mean_cost_usd"], 0.25);
    assert_eq!(s["median_wall_clock_s"], 25.0);
    assert_eq!(s["as_of"], "2026-11-09T12:00:00Z");
    assert_eq!(
        s["note"],
        "small sample: shows large problems, not small differences"
    );
    assert!(s.get("unknown_cost_rows").is_none());
    assert!(s.get("cost_overflow").is_none());

    // One unknown cost makes the totals unknown, never a smaller number.
    let mut rows = rows.to_vec();
    rows[1].cost_usd = None;
    let s = summarize("lead-only", &rows, as_of);
    assert_eq!(s["total_cost_usd"], Value::Null);
    assert_eq!(s["mean_cost_usd"], Value::Null);
    assert_eq!(s["unknown_cost_rows"], 1);
}

/// A Fusor home whose one session logged a single turn costing `cost`, as Fusor writes it.
fn session_store_with_turn(dir: &Path, cost: Decimal) {
    session_store_with_turns(dir, &[cost]);
}

/// A Fusor home whose one session logged one turn per entry of `costs`.
fn session_store_with_turns(dir: &Path, costs: &[Decimal]) {
    let store = SessionStore::open(dir).unwrap();
    let t0: Timestamp = "2026-11-09T10:00:00Z".parse().unwrap();
    let meta = SessionMeta {
        created_at: t0,
        cwd: PathBuf::from("/tmp"),
        project_root: PathBuf::from("/tmp"),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    };
    let (id, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let turn = |cost: Decimal| LogEvent::ModelTurn {
        draft: None,
        model: "claude-opus-5-5".into(),
        request: RequestMeta {
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H1,
            max_tokens: Some(64_000),
            prefix: BlobRef {
                sha256: "a".repeat(64),
                len: 100,
            },
            message_count: 1,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "working".into(),
                extra: Default::default(),
            }],
        },
        usage: Usage {
            input: 1000,
            output: 200,
            ..Usage::default()
        },
        cost_usd: cost,
        stop: StopReason::ToolUse,
        duration_ms: 1_000,
        billing: None,
        compaction: None,
    };
    let mut lines = String::new();
    let events =
        std::iter::once(LogEvent::SessionStarted { meta }).chain(costs.iter().map(|c| turn(*c)));
    for (seq, event) in events.enumerate() {
        let record = LogRecord {
            seq: seq as u64,
            ts: t0,
            schema: SCHEMA_VERSION,
            event,
        };
        lines.push_str(&serde_json::to_string(&record).unwrap());
        lines.push('\n');
    }
    let log = dir.join("sessions").join(id.to_string()).join("log.jsonl");
    fs::write(log, lines).unwrap();
}

#[test]
fn task_timeout_kills_agent_and_records_failure() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("slow", repo.path(), &sha, &["true"])]);
    let sessions = h.path("sessions-template");
    session_store_with_turn(&sessions, Decimal::new(123, 4));
    let start = Instant::now();
    h.run(
        &["--task-timeout-s", "1"],
        &[
            ("STUB_SLEEP", "60"),
            ("STUB_SESSIONS_FROM", sessions.to_str().unwrap()),
        ],
    );
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );

    let r = &h.rows()[0];
    assert_eq!(r["resolved"], false);
    assert_eq!(r["error_class"], "timeout");
    assert_eq!(r["exit_code"], Value::Null);
    // The spend comes back from the session log: the one turn's cost.
    assert_eq!(r["cost_usd"], 0.0123, "{r}");
    let s = h.summary();
    assert_eq!(s["n"], 1);
    assert_eq!(s["resolved"], 0);
    assert_eq!(s["total_cost_usd"], 0.0123);
    assert!(s.get("unknown_cost_rows").is_none(), "{s}");
}

#[test]
fn task_timeout_without_a_session_log_records_unknown_cost() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("slow", repo.path(), &sha, &["true"])]);
    h.run(&["--task-timeout-s", "1"], &[("STUB_SLEEP", "60")]);

    let r = &h.rows()[0];
    assert_eq!(r["error_class"], "timeout");
    assert_eq!(r["cost_usd"], Value::Null);
    let s = h.summary();
    assert_eq!(s["total_cost_usd"], Value::Null);
    assert_eq!(s["unknown_cost_rows"], 1);
}

/// A directory holding a `git` that waits `secs` before a `clone`, then runs the real git;
/// put first on `PATH`, it stands in for a slow runner.
fn slow_clone_git(secs: u32) -> TempDir {
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_owned();
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("git");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = clone ] && sleep {secs}; done\nexec {real} \"$@\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

#[test]
fn task_timeout_bounds_the_agent_and_not_the_clone_or_setup() {
    let (repo, sha) = fixture_repo();
    let mut task = local_task("slow", repo.path(), &sha, &["true"]);
    task["setup"] = json!(["sleep 2"]);
    let h = Harness::new(&[task]);
    let git = slow_clone_git(2);
    let path = format!(
        "{}:{}",
        git.path().display(),
        std::env::var("PATH").unwrap()
    );
    h.run(
        &["--task-timeout-s", "1"],
        &[("STUB_SLEEP", "60"), ("PATH", &path)],
    );

    // The clone and the setup each outlast the task timeout, yet the agent still runs and
    // is the step that times out.
    let r = &h.rows()[0];
    assert_eq!(r["error_class"], "timeout", "{r}");
    assert!(h.record().join("prompt").exists());
}

#[test]
fn local_clone_history_ends_at_commit() {
    let (repo, base) = fixture_repo();
    let dir = repo.path();
    git(dir, &["checkout", "-qb", "future"]);
    fs::write(dir.join("src.txt"), "fixed\n").unwrap();
    git(dir, &["commit", "-qam", "the fix"]);
    git(dir, &["tag", "v1"]);
    git(dir, &["checkout", "-q", "main"]);
    let h = Harness::new(&[local_task("t1", dir, &base, &["true"])]);
    h.run(&[], &[]);

    // What the agent saw: no commit after the task's commit, on any ref.
    assert_eq!(h.recorded("log-all").trim(), base);
    assert_eq!(h.rows()[0]["error_class"], Value::Null);
}

/// A SWE-bench task line, its dataset row and the agent settings for the library tests.
fn swebench_case(base: &str) -> (fusor_eval::manifest::Task, Value, AgentSpec) {
    let line = json!({
        "id": "repo__repo-1",
        "source": "SWE-bench Verified",
        "licence": "MIT",
        "runtime": {"swebench": {
            "dataset": "SWE-bench/SWE-bench_Verified",
            "instance_id": "repo__repo-1",
            "image": "swebench/sweb.eval.x86_64.repo_1776_repo-1:latest",
        }},
    });
    let task = parse_manifest(&line.to_string(), Path::new("/"))
        .unwrap()
        .remove(0);
    let row = json!({
        "instance_id": "repo__repo-1",
        "repo": "repo/repo",
        "base_commit": base,
        "problem_statement": "- src.txt says broken\n\nIt should say fixed.",
        "hints_text": "HINT: append the word fixed",
        "test_patch": "diff --git a/test.txt b/test.txt\n",
        "patch": "diff --git a/src.txt b/src.txt\n",
    });
    let spec = AgentSpec {
        bin: STUB.into(),
        model: "claude-opus-5-5".into(),
        effort: Some("medium".into()),
        profile: profile().into_bytes(),
        timeout: Duration::from_secs(60),
        budget_usd: Decimal::new(1000, 2),
        land_in_place: true,
        sidekick: None,
        critic_model: None,
        keys: vec!["ANTHROPIC_API_KEY"],
        approve_exec_config: false,
    };
    (task, row, spec)
}

/// The host environment a library run's testbed starts from: the stub's settings and keys.
fn stub_env(record: &Path) -> BTreeMap<String, String> {
    [
        ("PATH", std::env::var("PATH").unwrap()),
        ("HOME", std::env::var("HOME").unwrap()),
        ("STUB_RECORD", record.to_str().unwrap().to_owned()),
        ("STUB_EDIT", "src.txt".into()),
        ("STUB_NEW_FILE", "new.txt".into()),
        ("STUB_BINARY_FILE", "blob.bin".into()),
        ("ANTHROPIC_API_KEY", TEST_KEY.into()),
        ("OPENAI_API_KEY", "sk-openai-eval-test".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

#[test]
fn swebench_prompt_is_problem_statement_only() {
    let (repo, base) = fixture_repo();
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &work.path().join("predictions.jsonl"),
    );
    assert_eq!(r.error_class, None, "{r:?}");
    let prompt = fs::read_to_string(work.path().join("prompt")).unwrap();
    assert_eq!(prompt, row["problem_statement"].as_str().unwrap());
    assert!(!prompt.contains("HINT"));
}

#[test]
fn predictions_written_from_diff() {
    let (repo, base) = fixture_repo();
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let predictions = work.path().join("predictions.jsonl");
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &predictions,
    );
    assert_eq!(r.error_class, None, "{r:?}");
    assert!(!r.resolved, "a prediction is unresolved until graded");

    let text = fs::read_to_string(&predictions).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    let p = lines[0].as_object().unwrap();
    assert_eq!(p.len(), 3, "{p:?}");
    assert_eq!(p["instance_id"], "repo__repo-1");
    assert_eq!(p["model_name_or_path"], "fusor-lead-only");
    let patch = p["model_patch"].as_str().unwrap();
    assert!(patch.contains("+fixed"), "{patch}");
    assert!(patch.contains("+++ b/new.txt"), "{patch}");
    assert!(patch.contains("GIT binary patch"), "{patch}");

    // The patch applies to a fresh checkout at the base commit.
    let (fresh, _) = fixture_repo();
    fs::write(fresh.path().join("p.diff"), patch).unwrap();
    git(fresh.path(), &["apply", "--check", "p.diff"]);
}

/// Commits `file` (contents "pinned") in `dir` as `email`, author and committer both, with
/// `message`; returns the commit.
fn commit_as(dir: &Path, file: &str, email: &str, message: &str) -> String {
    commit_by(dir, file, email, email, message)
}

/// Commits `file` (contents "pinned") in `dir` with the author and committer addresses
/// given, and `message`; returns the commit.
fn commit_by(dir: &Path, file: &str, author: &str, committer: &str, message: &str) -> String {
    fs::write(dir.join(file), "pinned\n").unwrap();
    git(dir, &["add", file]);
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "commit", "-qm", message])
        .env("GIT_AUTHOR_NAME", "SWE-bench")
        .env("GIT_AUTHOR_EMAIL", author)
        .env("GIT_COMMITTER_NAME", "SWE-bench")
        .env("GIT_COMMITTER_EMAIL", committer)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    git(dir, &["rev-parse", "HEAD"])
}

/// Adds a commit on `fixture_repo`'s base as the SWE-bench images do, changing
/// `setup.cfg`; returns that commit.
fn add_setup_commit(dir: &Path) -> String {
    commit_as(dir, "setup.cfg", "setup@swebench.com", "SWE-bench")
}

/// Runs the history strip on `dir` with `protected` as the files a setup commit must not
/// touch.
fn strip(dir: &Path, base: &str, protected: &[&str]) -> Result<(), String> {
    let tb = LocalTestbed::new(dir);
    let log = TempDir::new().unwrap();
    let protected: Vec<String> = protected.iter().map(|s| (*s).to_owned()).collect();
    swebench::prepare_history(&tb, base, &protected, &log.path().join("prepare.log"))
}

#[test]
fn swebench_setup_commit_after_base_is_kept_and_not_in_the_prediction() {
    let (repo, base) = fixture_repo();
    let tip = add_setup_commit(repo.path());
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let predictions = work.path().join("predictions.jsonl");
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &predictions,
    );
    assert_eq!(r.error_class, None, "{r:?}");
    // What the agent saw: history ending at the image's setup commit.
    assert_eq!(
        fs::read_to_string(work.path().join("log-all"))
            .unwrap()
            .trim(),
        format!("{tip}\n{base}")
    );

    let text = fs::read_to_string(&predictions).unwrap();
    let p: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    let patch = p["model_patch"].as_str().unwrap();
    assert!(patch.contains("+fixed"), "{patch}");
    assert!(!patch.contains("setup.cfg"), "{patch}");

    // The patch applies where the harness applies it: the image's HEAD, setup commit included.
    let (fresh, _) = fixture_repo();
    add_setup_commit(fresh.path());
    fs::write(fresh.path().join("p.diff"), patch).unwrap();
    git(fresh.path(), &["apply", "--check", "p.diff"]);
}

#[test]
fn setup_commit_from_the_config_address_is_kept() {
    let (repo, base) = fixture_repo();
    let tip = commit_as(
        repo.path(),
        "setup.cfg",
        "setup@swebench.config",
        "SWE-bench",
    );
    strip(repo.path(), &base, &["test.txt"]).unwrap();
    assert_eq!(git(repo.path(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn commit_after_base_from_another_author_is_refused() {
    let (repo, base) = fixture_repo();
    commit_as(repo.path(), "setup.cfg", "someone@example.com", "SWE-bench");
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("not the SWE-bench setup commit"), "{err}");
}

#[test]
fn setup_address_compared_exactly() {
    // `setup@swebench_com` would match the address as a regex with an unescaped '.'.
    let (repo, base) = fixture_repo();
    commit_as(repo.path(), "setup.cfg", "setup@swebench_com", "SWE-bench");
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("not the SWE-bench setup commit"), "{err}");
}

#[test]
fn setup_commit_with_another_message_is_refused() {
    let (repo, base) = fixture_repo();
    commit_as(
        repo.path(),
        "setup.cfg",
        "setup@swebench.com",
        "SWE-bench fix",
    );
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("not the SWE-bench setup commit"), "{err}");
}

#[test]
fn head_behind_base_is_refused() {
    let (repo, older) = fixture_repo();
    let base = add_setup_commit(repo.path());
    git(repo.path(), &["checkout", "-q", &older]);
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("not the base commit"), "{err}");
}

#[test]
fn setup_commit_then_another_author_is_refused() {
    let (repo, base) = fixture_repo();
    add_setup_commit(repo.path());
    commit_as(repo.path(), "src.txt", "someone@example.com", "the fix");
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("2 commits after the base commit"), "{err}");
}

#[test]
fn two_setup_commits_are_refused() {
    let (repo, base) = fixture_repo();
    add_setup_commit(repo.path());
    commit_as(repo.path(), "other.cfg", "setup@swebench.com", "SWE-bench");
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("2 commits after the base commit"), "{err}");
}

#[test]
fn setup_commit_touching_a_test_patch_file_is_refused() {
    let (repo, base) = fixture_repo();
    commit_as(repo.path(), "test.txt", "setup@swebench.com", "SWE-bench");
    let err = strip(repo.path(), &base, &["test.txt"]).unwrap_err();
    assert!(err.contains("test.txt"), "{err}");
}

#[test]
fn setup_commit_changing_only_a_protected_files_mode_is_kept() {
    // Some images' setup commit makes every file executable, test files included.
    let (repo, _) = fixture_repo();
    let dir = repo.path();
    let base = commit_as(dir, "test.txt", "t@example.com", "add test");
    fs::set_permissions(dir.join("test.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    git(dir, &["add", "test.txt"]);
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "commit", "-qm", "SWE-bench"])
        .env("GIT_AUTHOR_NAME", "SWE-bench")
        .env("GIT_AUTHOR_EMAIL", "setup@swebench.com")
        .env("GIT_COMMITTER_NAME", "SWE-bench")
        .env("GIT_COMMITTER_EMAIL", "setup@swebench.com")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let tip = git(dir, &["rev-parse", "HEAD"]);
    strip(dir, &base, &["test.txt"]).unwrap();
    assert_eq!(git(dir, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn swebench_setup_commit_touching_the_rows_test_patch_is_refused() {
    let (repo, base) = fixture_repo();
    // swebench_case's test_patch names test.txt.
    commit_as(repo.path(), "test.txt", "setup@swebench.com", "SWE-bench");
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &work.path().join("predictions.jsonl"),
    );
    assert_eq!(r.error_class.as_deref(), Some("testbed_failed"), "{r:?}");
    assert!(!work.path().join("prompt").exists(), "the agent ran");
}

#[test]
fn setup_commit_with_a_foreign_committer_is_refused() {
    let (repo, base) = fixture_repo();
    commit_by(
        repo.path(),
        "setup.cfg",
        "setup@swebench.com",
        "someone@example.com",
        "SWE-bench",
    );
    let err = strip(repo.path(), &base, &[]).unwrap_err();
    assert!(err.contains("not the SWE-bench setup commit"), "{err}");
}

#[test]
fn merge_setup_commit_is_refused() {
    // A merge of the base commit and an older ancestor of it: one commit after the base,
    // by the setup address, but with two parents.
    let (repo, older) = fixture_repo();
    let dir = repo.path();
    let base = commit_as(dir, "other.txt", "t@example.com", "base");
    let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
    let out = Command::new("git")
        .args([
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-p",
            &older,
            "-m",
            "SWE-bench",
        ])
        .env("GIT_AUTHOR_NAME", "SWE-bench")
        .env("GIT_AUTHOR_EMAIL", "setup@swebench.com")
        .env("GIT_COMMITTER_NAME", "SWE-bench")
        .env("GIT_COMMITTER_EMAIL", "setup@swebench.com")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let merge = String::from_utf8(out.stdout).unwrap().trim().to_owned();
    git(dir, &["reset", "-q", "--hard", &merge]);
    assert_eq!(
        git(dir, &["rev-list", "--count", &format!("{base}..HEAD")]),
        "1"
    );
    let err = strip(dir, &base, &[]).unwrap_err();
    assert!(err.contains("not the SWE-bench setup commit"), "{err}");
}

#[test]
fn swebench_setup_commit_touching_the_rows_gold_patch_is_refused() {
    let (repo, base) = fixture_repo();
    // swebench_case's gold patch names src.txt.
    commit_as(repo.path(), "src.txt", "setup@swebench.com", "SWE-bench");
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &work.path().join("predictions.jsonl"),
    );
    assert_eq!(r.error_class.as_deref(), Some("testbed_failed"), "{r:?}");
    assert!(!work.path().join("prompt").exists(), "the agent ran");
}

#[test]
fn patch_files_reads_plain_headers() {
    let patch = "diff --git a/src/x.py b/src/x.py\n--- a/src/x.py\n+++ b/src/x.py\n\
                 @@ -1 +1 @@\n-a\n+b\ndiff --git a/t.py b/t.py\nnew file mode 100644\n";
    assert_eq!(swebench::patch_files(patch).unwrap(), ["src/x.py", "t.py"]);
}

#[test]
fn patch_files_reads_a_path_holding_b_slash() {
    let patch = "diff --git a/x b/y b/x b/y\n--- a/x b/y\n+++ b/x b/y\n";
    assert_eq!(swebench::patch_files(patch).unwrap(), ["x b/y"]);
}

#[test]
fn patch_files_reads_a_rename_from_its_extended_headers() {
    let patch = "diff --git a/old.py b/new.py\nsimilarity index 90%\n\
                 rename from old.py\nrename to new.py\n--- a/old.py\n+++ b/new.py\n";
    assert_eq!(swebench::patch_files(patch).unwrap(), ["old.py", "new.py"]);
}

#[test]
fn patch_files_refuses_a_quoted_header() {
    let patch = "diff --git \"a/sp\\303\\251c.py\" \"b/sp\\303\\251c.py\"\n";
    assert!(swebench::patch_files(patch).is_err());
}

#[test]
fn patch_files_refuses_differing_paths_without_rename_headers() {
    let patch = "diff --git a/old.py b/new.py\n--- a/old.py\n+++ b/new.py\n";
    assert!(swebench::patch_files(patch).is_err());
}

#[test]
fn unreadable_test_patch_stops_the_task_before_the_agent() {
    let (repo, base) = fixture_repo();
    let (task, mut row, spec) = swebench_case(&base);
    row["test_patch"] = json!("diff --git \"a/t\\303.txt\" \"b/t\\303.txt\"\n");
    let work = TempDir::new().unwrap();
    let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &work.path().join("predictions.jsonl"),
    );
    assert_eq!(
        r.error_class.as_deref(),
        Some("dataset_row_invalid"),
        "{r:?}"
    );
    assert!(!work.path().join("prompt").exists(), "the agent ran");
}

/// A local testbed whose `git rev-parse` of `HEAD` fails.
struct NoHead(LocalTestbed);

impl Testbed for NoHead {
    fn command(&self, argv: &[String], env: &[(String, String)], pass: &[&str]) -> Command {
        if argv.first().is_some_and(|a| a == "git") && argv.iter().any(|a| a == "rev-parse") {
            return Command::new("false");
        }
        self.0.command(argv, env, pass)
    }
    fn install_home(&mut self, profile: &[u8]) -> std::io::Result<Vec<(String, String)>> {
        self.0.install_home(profile)
    }
    fn save_home(&self, dest: &Path) -> std::io::Result<()> {
        self.0.save_home(dest)
    }
    fn kill_leftovers(&self) {
        self.0.kill_leftovers()
    }
}

#[test]
fn unreadable_testbed_head_stops_the_task_before_the_agent() {
    let (repo, base) = fixture_repo();
    let (task, row, spec) = swebench_case(&base);
    let work = TempDir::new().unwrap();
    let mut tb = NoHead(LocalTestbed::with_env(repo.path(), stub_env(work.path())));
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &work.path().join("predictions.jsonl"),
    );
    assert_eq!(r.error_class.as_deref(), Some("testbed_failed"), "{r:?}");
    assert_eq!(r.cost_usd, Some(Decimal::ZERO));
    assert!(!work.path().join("prompt").exists(), "the agent ran");
}

#[test]
fn local_git_history_ends_at_base() {
    let (repo, base) = fixture_repo();
    let dir = repo.path();
    git(dir, &["checkout", "-qb", "future"]);
    fs::write(dir.join("src.txt"), "fixed\n").unwrap();
    git(dir, &["commit", "-qam", "the fix"]);
    let later = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["tag", "v1"]);
    git(dir, &["checkout", "-q", "main"]);

    fs::create_dir_all(dir.join(".git/rr-cache/abc")).unwrap();
    fs::write(dir.join(".git/rr-cache/abc/postimage"), "fixed\n").unwrap();
    let tb = LocalTestbed::new(dir);
    let log = TempDir::new().unwrap();
    swebench::prepare_history(&tb, &base, &[], &log.path().join("prepare.log")).unwrap();
    assert!(!dir.join(".git/rr-cache").exists());
    assert_eq!(git(dir, &["log", "--all", "--format=%H"]), base);
    assert_eq!(git(dir, &["rev-parse", "HEAD"]), base);
    let gone = Command::new("git")
        .args(["cat-file", "-e", &later])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(
        !gone.success(),
        "the later commit is still in the object store"
    );
}

#[test]
fn swebench_report_maps_to_resolved() {
    let report: Value = serde_json::from_str(&fs::read_to_string(REPORT).unwrap()).unwrap();
    let mut rows = vec![
        ResultRow::new("a", "lead-only"),
        ResultRow::new("b", "lead-only"),
    ];
    apply_swebench_report(&mut rows, &report);
    assert!(rows[0].resolved);
    assert!(!rows[1].resolved);
    assert_eq!(rows[1].error_class, None);
}

/// Docker test support: an image whose `/testbed` repo has `main` at a base commit and a
/// later commit on `future` and tag `v1`.
mod docker {
    use super::*;

    pub struct Image {
        pub tag: String,
        pub base: String,
        pub later: String,
    }

    impl Drop for Image {
        fn drop(&mut self) {
            let _ = Command::new("docker")
                .args(["rmi", "-f", &self.tag])
                .output();
        }
    }

    pub fn build() -> Image {
        let ctx = TempDir::new().unwrap();
        fs::write(
            ctx.path().join("Dockerfile"),
            "FROM alpine:3.20\n\
             RUN apk add --no-cache git\n\
             RUN git config --global user.email t@example.com && git config --global user.name t \
             && mkdir /testbed && cd /testbed && git init -q -b main \
             && echo broken > src.txt && git add . && git commit -qm base \
             && git checkout -qb future && echo fixed > src.txt && git commit -qam fix \
             && git tag v1 && git checkout -q main\n",
        )
        .unwrap();
        let tag = format!("fusor-eval-test:{}", std::process::id());
        let ok = Command::new("docker")
            .args(["build", "-q", "-t", &tag])
            .arg(ctx.path())
            .status()
            .unwrap();
        assert!(ok.success());
        let mut image = Image {
            tag,
            base: String::new(),
            later: String::new(),
        };
        let rev = |r: &str| {
            let out = Command::new("docker")
                .args([
                    "run",
                    "--rm",
                    &image.tag,
                    "git",
                    "-C",
                    "/testbed",
                    "rev-parse",
                    r,
                ])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let (base, later) = (rev("main"), rev("future"));
        image.base = base;
        image.later = later;
        image
    }
}

#[test]
#[ignore = "needs docker"]
fn predictions_written_from_container_diff() {
    let image = docker::build();
    let work = TempDir::new().unwrap();
    // The container has no bash, so a small sh agent stands in for the Linux build.
    let agent = work.path().join("agent.sh");
    fs::write(
        &agent,
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'fusor 0.0.0-stub (stubsha1)'; exit 0; }\n\
         echo fixed >> src.txt\n\
         echo '{\"type\":\"result\",\"num_turns\":1,\"total_cost_usd\":0.5,\"fusor\":{\"total_cost_usd\":\"0.5\",\"model_usage\":{},\"outcome\":{\"kind\":\"completed\",\"exit_code\":0}}}'\n",
    )
    .unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();

    let (task, row, mut spec) = swebench_case(&image.base);
    spec.bin = swebench::CONTAINER_FUSOR.into();
    let mut tb =
        swebench::DockerTestbed::start(&image.tag, None, &agent, "fusor-eval-test-diff").unwrap();
    let predictions = work.path().join("predictions.jsonl");
    let r = swebench::run_instance(
        &spec,
        "lead-only",
        &task,
        &row,
        &mut tb,
        &work.path().join("logs"),
        &predictions,
    );
    drop(tb);
    assert_eq!(r.error_class, None, "{r:?}");
    assert_eq!(r.cost_usd, Some(Decimal::new(5, 1)));
    let text = fs::read_to_string(&predictions).unwrap();
    assert_eq!(text.lines().count(), 1);
    let p: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert!(p["model_patch"].as_str().unwrap().contains("+fixed"), "{p}");
}

#[test]
#[ignore = "needs docker"]
fn container_git_history_ends_at_base() {
    let image = docker::build();
    let work = TempDir::new().unwrap();
    let agent = work.path().join("agent.sh");
    fs::write(&agent, "#!/bin/sh\n").unwrap();
    let tb = swebench::DockerTestbed::start(&image.tag, None, &agent, "fusor-eval-test-history")
        .unwrap();
    swebench::prepare_history(&tb, &image.base, &[], &work.path().join("prepare.log")).unwrap();
    let out = tb
        .command(
            &[
                "git".into(),
                "log".into(),
                "--all".into(),
                "--format=%H".into(),
            ],
            &[],
            &[],
        )
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), image.base);
    let gone = tb
        .command(
            &[
                "git".into(),
                "cat-file".into(),
                "-e".into(),
                image.later.clone(),
            ],
            &[],
            &[],
        )
        .status()
        .unwrap();
    assert!(!gone.success());
}

#[test]
fn task_budget_reaches_the_agent() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    h.run(&["--task-budget-usd", "2.5"], &[]);
    let args = h.recorded("args");
    let args: Vec<&str> = args.lines().collect();
    let at = args.iter().position(|a| *a == "--max-budget-usd").unwrap();
    assert_eq!(args[at + 1], "2.5");
}

#[test]
fn cli_caps_the_task_timeout() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    for bad in ["0", "86401"] {
        let out = h.command(&["--task-timeout-s", bad], &[]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad}: {out:?}");
    }
}

fn pid_alive(pid: &str) -> bool {
    let pid = rustix::process::Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    rustix::process::test_kill_process(pid).is_ok()
}

#[test]
fn sigint_stops_the_agent_cleans_up_and_exits_130() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[
        local_task("slow", repo.path(), &sha, &["true"]),
        local_task("never", repo.path(), &sha, &["true"]),
    ]);
    let mut child = h
        .command(&[], &[("STUB_SLEEP", "60")])
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Wait for the stub's sleep to start.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !h.record().join("sleep-pid").exists() {
        assert!(Instant::now() < deadline, "the stub never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let stub = h.recorded("pid");
    let sleeper = h.recorded("sleep-pid");
    // Ctrl-C reaches fusor-eval's group; the agent runs in a group of its own.
    let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    rustix::process::kill_process_group(group, rustix::process::Signal::INT).unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "fusor-eval did not exit");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(130));
    assert!(!pid_alive(&stub), "the stub survived");
    assert!(!pid_alive(&sleeper), "the stub's child survived");
    let cwds = h.recorded("cwds");
    for dir in cwds.lines() {
        assert!(!Path::new(dir).exists(), "{dir} was left behind");
    }
    let home = h
        .recorded("env")
        .lines()
        .find_map(|l| l.strip_prefix("FUSOR_HOME=").map(str::to_owned))
        .unwrap();
    assert!(!Path::new(&home).exists(), "{home} was left behind");
    let rows = h.rows();
    assert_eq!(rows.len(), 1, "the second task must not start");
    assert_eq!(rows[0]["error_class"], "interrupted");
    assert_eq!(h.summary()["n"], 1);
}

fn swebench_line(id: &str, instance_id: &str) -> Value {
    json!({
        "id": id,
        "source": "SWE-bench Verified",
        "licence": "MIT",
        "runtime": {"swebench": {
            "dataset": "SWE-bench/SWE-bench_Verified",
            "instance_id": instance_id,
            "image": "swebench/img:latest",
        }},
    })
}

#[test]
fn swebench_manifest_rejects_id_unlike_instance_id() {
    let err = parse_manifest(&swebench_line("a", "b").to_string(), Path::new("/")).unwrap_err();
    assert!(err.to_string().contains("instance_id"), "{err}");
}

#[test]
fn swebench_manifest_rejects_duplicate_instance_ids() {
    let line = swebench_line("a", "a").to_string();
    let err = parse_manifest(&format!("{line}\n{line}\n"), Path::new("/")).unwrap_err();
    assert!(err.to_string().contains("instance_id"), "{err}");
}

#[test]
fn manifest_rejects_values_starting_with_a_dash() {
    let mut cases = Vec::new();
    let mut l = swebench_line("a", "a");
    l["runtime"]["swebench"]["image"] = json!("--privileged");
    cases.push(l);
    let mut l = swebench_line("-a", "-a");
    l["runtime"]["swebench"]["instance_id"] = json!("-a");
    cases.push(l);
    cases.push(local_task("t1", Path::new("/r"), "--orphan", &["true"]));
    cases.push(local_task(
        "t1",
        Path::new("--upload-pack=x"),
        "abc",
        &["true"],
    ));
    let mut l = local_task("t1", Path::new("/r"), "abc", &["true"]);
    l["acceptance_files"] = json!([{"path": "-x", "from": "check.sh"}]);
    cases.push(l);
    let mut l = local_task("t1", Path::new("/r"), "abc", &["true"]);
    l["acceptance_files"] = json!([{"path": "x", "from": "-check.sh"}]);
    cases.push(l);
    for c in cases {
        let err = parse_manifest(&c.to_string(), Path::new("/")).unwrap_err();
        assert!(err.to_string().contains("-"), "{c}: {err}");
    }
}

#[test]
fn manifest_rejects_bad_acceptance_timeouts() {
    for t in [0, 86_401] {
        let mut l = local_task("t1", Path::new("/r"), "abc", &["true"]);
        l["acceptance"][0]["timeout_s"] = json!(t);
        let err = parse_manifest(&l.to_string(), Path::new("/")).unwrap_err();
        assert!(err.to_string().contains("timeout_s"), "{t}: {err}");
    }
}

#[test]
fn run_timed_with_an_unrepresentable_timeout_does_not_panic() {
    let null = || fs::File::create("/dev/null").unwrap();
    let exit = run_timed(Command::new("true"), null(), null(), Duration::MAX);
    assert!(matches!(exit, Exit::SpawnFailed(_)), "{exit:?}");
}

#[test]
fn summary_cost_overflow_is_unknown() {
    let as_of = "2026-11-09T12:00:00Z".parse().unwrap();
    let mut rows = vec![row("a", true, None, 1.0), row("b", true, None, 1.0)];
    for r in &mut rows {
        r.cost_usd = Some(Decimal::MAX);
    }
    let s = summarize("lead-only", &rows, as_of);
    assert_eq!(s["total_cost_usd"], Value::Null);
    assert_eq!(s["mean_cost_usd"], Value::Null);
    // No row's cost is unknown, so the overflow is what explains the null.
    assert!(s.get("unknown_cost_rows").is_none(), "{s}");
    assert_eq!(s["cost_overflow"], true);
}

#[test]
fn logged_spend_overflow_is_unknown() {
    let home = TempDir::new().unwrap();
    session_store_with_turns(home.path(), &[Decimal::MAX, Decimal::MAX]);
    assert_eq!(logged_spend(home.path()), None);
    let home = TempDir::new().unwrap();
    session_store_with_turns(home.path(), &[Decimal::new(1, 2), Decimal::new(2, 2)]);
    assert_eq!(logged_spend(home.path()), Some(Decimal::new(3, 2)));
}

#[test]
fn unreadable_output_recovers_spend_from_the_log() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    let sessions = h.path("sessions-template");
    session_store_with_turn(&sessions, Decimal::new(123, 4));
    h.run(
        &[],
        &[
            ("STUB_BAD_OUTPUT", "1"),
            ("STUB_SESSIONS_FROM", sessions.to_str().unwrap()),
        ],
    );
    let r = &h.rows()[0];
    assert_eq!(r["error_class"], "invalid_agent_output");
    assert_eq!(r["cost_usd"], 0.0123, "{r}");
}

#[test]
fn prediction_missing_from_report_is_not_graded() {
    let report: Value = serde_json::from_str(&fs::read_to_string(REPORT).unwrap()).unwrap();
    let mut rows = vec![
        ResultRow::new("a", "lead-only"),
        ResultRow::new("c", "lead-only"),
        ResultRow::new("d", "lead-only"),
    ];
    rows[1].error_class = Some("max_turns".into());
    swebench::mark_not_graded(&mut rows, &["a".into(), "c".into(), "d".into()], &report);
    assert_eq!(rows[0].error_class, None);
    assert_eq!(rows[1].error_class.as_deref(), Some("not_graded"));
    assert_eq!(rows[1].prior_error_class.as_deref(), Some("max_turns"));
    assert_eq!(rows[2].error_class.as_deref(), Some("not_graded"));
}

/// A repo that borrows its objects from `fixture` through alternates, with the fix commit
/// reachable on a remote-tracking ref; returns it, the base and the fix commit.
fn shared_clone() -> (TempDir, TempDir, String, String) {
    let (origin, base) = fixture_repo();
    let dir = origin.path();
    git(dir, &["checkout", "-qb", "future"]);
    fs::write(dir.join("src.txt"), "fixed\n").unwrap();
    git(dir, &["commit", "-qam", "the fix"]);
    let fix = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "main"]);
    let shared = TempDir::new().unwrap();
    git(
        shared.path(),
        &["clone", "-q", "--shared", dir.to_str().unwrap(), "."],
    );
    (origin, shared, base, fix)
}

#[test]
fn local_clone_does_not_borrow_objects_through_alternates() {
    let (_origin, shared, base, fix) = shared_clone();
    let h = Harness::new(&[local_task("t1", shared.path(), &base, &["true"])]);
    h.run(&[], &[]);
    assert_eq!(h.rows()[0]["error_class"], Value::Null, "{:?}", h.rows());
    assert!(!h.record().join("has-alternates").exists());
    let objects = h.recorded("objects");
    assert!(objects.lines().any(|o| o == base), "{objects}");
    assert!(
        !objects.lines().any(|o| o == fix),
        "the fix commit is reachable"
    );
}

#[test]
fn history_strip_refuses_a_repo_with_alternates() {
    let (_origin, shared, base, _fix) = shared_clone();
    let tb = LocalTestbed::new(shared.path());
    let log = TempDir::new().unwrap();
    let err =
        swebench::prepare_history(&tb, &base, &[], &log.path().join("prepare.log")).unwrap_err();
    assert!(err.contains("alternates"), "{err}");
}

const FAKE_BIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/bin");

/// A SWE-bench run through the binary, with the fake `docker` and `python` on `PATH`: one
/// instance whose testbed is a copy of a fixture repo at its base commit.
struct SweRun {
    h: Harness,
    _testbed: TempDir,
}

impl SweRun {
    fn new() -> Self {
        let (testbed, base) = fixture_repo();
        let h = Harness::new(&[swebench_line("repo__repo-1", "repo__repo-1")]);
        let row = json!({
            "instance_id": "repo__repo-1",
            "repo": "repo/repo",
            "base_commit": base,
            "problem_statement": "src.txt says broken",
            "hints_text": "",
            "test_patch": "",
            "patch": "",
        });
        fs::write(h.path("rows.jsonl"), format!("{row}\n")).unwrap();
        fs::create_dir(h.path("docker")).unwrap();
        Self {
            h,
            _testbed: testbed,
        }
    }

    fn docker_root(&self) -> PathBuf {
        self.h.path("docker")
    }

    fn command(&self, extra_env: &[(&str, &str)]) -> Command {
        self.command_with(&[], extra_env)
    }

    fn command_with(&self, extra_args: &[&str], extra_env: &[(&str, &str)]) -> Command {
        let path = format!("{FAKE_BIN}:{}", std::env::var("PATH").unwrap());
        let root = self.docker_root();
        let rows = self.h.path("rows.jsonl");
        let testbed = self._testbed.path().to_str().unwrap().to_owned();
        let mut env = vec![
            ("PATH", path.as_str()),
            ("STUB_DOCKER_ROOT", root.to_str().unwrap()),
            ("STUB_TESTBED", testbed.as_str()),
            ("STUB_ROWS", rows.to_str().unwrap()),
            ("STUB_EDIT", "src.txt"),
        ];
        env.extend_from_slice(extra_env);
        let mut args = vec!["--container-fusor-bin", STUB];
        args.extend_from_slice(extra_args);
        self.h.command(&args, &env)
    }

    /// The fake containers still present.
    fn containers(&self) -> Vec<String> {
        fs::read_dir(self.docker_root())
            .unwrap()
            .filter_map(|e| {
                let e = e.unwrap();
                e.file_type()
                    .unwrap()
                    .is_dir()
                    .then(|| e.file_name().into_string().unwrap())
            })
            .collect()
    }
}

/// Starts `cmd` in its own process group, waits for `ready` to exist, sends the group
/// `signals` SIGINTs 300 ms apart, and returns its exit status and the time from the
/// first signal to the exit.
fn interrupt(
    mut cmd: Command,
    ready: &Path,
    signals: usize,
) -> (std::process::ExitStatus, Duration) {
    let mut child = cmd
        .process_group(0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        if let Some(s) = child.try_wait().unwrap() {
            panic!("fusor-eval exited before {}: {s:?}", ready.display());
        }
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            ready.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    let first = Instant::now();
    for i in 0..signals {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        rustix::process::kill_process_group(group, rustix::process::Signal::INT).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(s) = child.try_wait().unwrap() {
            return (s, first.elapsed());
        }
        assert!(Instant::now() < deadline, "fusor-eval did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn swebench_run_grades_with_the_harness() {
    let s = SweRun::new();
    let out = s
        .command(&[("STUB_RESOLVED_IDS", "repo__repo-1")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let r = &s.h.rows()[0];
    assert_eq!(r["resolved"], true, "{r}");
    assert_eq!(r["error_class"], Value::Null, "{r}");
    assert_eq!(r["cost_usd"], 0.25);
    let p = fs::read_to_string(s.h.out().join("predictions.jsonl")).unwrap();
    assert!(p.contains("+fixed"), "{p}");
    // The agent's prompt is the problem statement.
    assert_eq!(s.h.recorded("prompt"), "src.txt says broken");
    assert!(s.containers().is_empty(), "{:?}", s.containers());
}

#[test]
fn signal_during_grading_exits_130() {
    let s = SweRun::new();
    let (status, _) = interrupt(
        s.command(&[("STUB_HARNESS_SLEEP", "60")]),
        &s.docker_root().join("harness-sleep-pid"),
        1,
    );
    assert_eq!(status.code(), Some(130));
    let root = s.docker_root();
    for pid in ["harness-pid", "harness-sleep-pid"] {
        let pid = fs::read_to_string(root.join(pid)).unwrap();
        assert!(!pid_alive(&pid), "the harness survived");
    }
    let r = &s.h.rows()[0];
    assert_eq!(r["error_class"], "not_graded", "{r}");
    assert_eq!(r["resolved"], false);
    assert_eq!(s.h.summary()["n"], 1);
    assert!(s.containers().is_empty(), "{:?}", s.containers());
}

#[test]
fn signal_during_history_strip_records_interrupted() {
    let s = SweRun::new();
    let (status, _) = interrupt(
        s.command(&[("STUB_EXEC_SLEEP_ON", "reflog expire")]),
        &s.docker_root().join("exec-sleep-pid"),
        1,
    );
    assert_eq!(status.code(), Some(130));
    let pid = fs::read_to_string(s.docker_root().join("exec-sleep-pid")).unwrap();
    assert!(!pid_alive(&pid), "the history strip survived");
    let r = &s.h.rows()[0];
    assert_eq!(r["error_class"], "interrupted", "{r}");
    // The agent never started.
    assert!(!s.h.record().join("prompt").exists());
    assert!(s.containers().is_empty(), "{:?}", s.containers());
}

#[test]
fn third_signal_exits_at_once() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("stubborn", repo.path(), &sha, &["true"])]);
    let (status, took) = interrupt(
        h.command(&[], &[("STUB_SLEEP", "60"), ("STUB_IGNORE_TERM", "1")]),
        &h.record().join("sleep-pid"),
        3,
    );
    // The stub ignores SIGTERM, so the grace period (5 s) would otherwise run out.
    let stub = h.recorded("pid");
    let sleeper = h.recorded("sleep-pid");
    let cwds = h.recorded("cwds");
    let home = h
        .recorded("env")
        .lines()
        .find_map(|l| l.strip_prefix("FUSOR_HOME=").map(str::to_owned))
        .unwrap();
    // This exit skips cleanup by design: clean up after the stub here.
    for pid in [&stub, &sleeper] {
        let pid = rustix::process::Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
    for dir in cwds.lines() {
        let _ = fs::remove_dir_all(Path::new(dir).parent().unwrap());
    }
    let _ = fs::remove_dir_all(Path::new(&home).parent().unwrap());

    assert_eq!(status.code(), Some(130));
    assert!(took < Duration::from_secs(3), "{took:?}");
}

#[test]
fn swebench_rejects_a_base_commit_that_is_not_a_full_sha() {
    let (repo, base) = fixture_repo();
    for bad in [base[..7].to_owned(), "z".repeat(40)] {
        let (task, mut row, spec) = swebench_case(&base);
        row["base_commit"] = json!(bad);
        let work = TempDir::new().unwrap();
        let mut tb = LocalTestbed::with_env(repo.path(), stub_env(work.path()));
        let r = swebench::run_instance(
            &spec,
            "lead-only",
            &task,
            &row,
            &mut tb,
            &work.path().join("logs"),
            &work.path().join("predictions.jsonl"),
        );
        assert_eq!(
            r.error_class.as_deref(),
            Some("dataset_row_invalid"),
            "{bad}"
        );
        assert!(
            !work.path().join("prompt").exists(),
            "the agent ran for {bad}"
        );
    }
}

#[test]
fn relative_repo_path_resolves_against_the_manifest_dir() {
    let h = Harness::new(&[json!({
        "id": "t1",
        "source": "test",
        "licence": "Apache-2.0",
        "runtime": "local",
        "repo": "src-repo",
        "commit": "HEAD",
        "prompt": "fix src.txt",
        "setup": [],
        "acceptance": [{"command": "grep -q fixed src.txt", "timeout_s": 30}],
    })]);
    let src = h.path("src-repo");
    fs::create_dir(&src).unwrap();
    git(&src, &["init", "-q", "-b", "main"]);
    fs::write(src.join("src.txt"), "broken\n").unwrap();
    git(&src, &["add", "."]);
    git(&src, &["commit", "-qm", "base"]);
    h.run(&[], &[("STUB_EDIT", "src.txt")]);
    let r = &h.rows()[0];
    assert_eq!(r["error_class"], Value::Null, "{r}");
    assert_eq!(r["resolved"], true, "{r}");
}

#[test]
fn local_repo_urls_are_kept_and_paths_resolved() {
    let base = TempDir::new().unwrap();
    fs::create_dir(base.path().join("src-repo")).unwrap();
    let repo_of = |repo: &str| {
        let line = local_task("t1", Path::new(repo), "abc", &["true"]);
        match parse_manifest(&line.to_string(), base.path())
            .unwrap()
            .remove(0)
            .kind
        {
            TaskKind::Local(t) => t.repo,
            TaskKind::Swebench(_) => unreachable!(),
        }
    };
    for url in [
        "https://github.com/example/proj",
        "ssh://git@github.com/example/proj.git",
        "git@github.com:example/proj.git",
        "/abs/repo",
    ] {
        assert_eq!(repo_of(url), url);
    }
    let canonical = fs::canonicalize(base.path().join("src-repo")).unwrap();
    assert_eq!(repo_of("src-repo"), canonical.to_str().unwrap());
    assert_eq!(repo_of("./src-repo"), canonical.to_str().unwrap());
}

#[test]
fn python_defaults_to_python3_and_can_be_overridden() {
    let calls = |s: &SweRun| -> Vec<String> {
        fs::read_to_string(s.docker_root().join("python-calls"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let s = SweRun::new();
    let out = s
        .command(&[("STUB_RESOLVED_IDS", "repo__repo-1")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    // The version check, the dataset load and the harness.
    assert_eq!(calls(&s), ["python3", "python3", "python3"]);

    let s = SweRun::new();
    let custom = s.h.path("custom-python");
    std::os::unix::fs::symlink(Path::new(FAKE_BIN).join("python3"), &custom).unwrap();
    let out = s
        .command_with(
            &["--python", custom.to_str().unwrap()],
            &[("STUB_RESOLVED_IDS", "repo__repo-1")],
        )
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        calls(&s),
        ["custom-python", "custom-python", "custom-python"]
    );
    assert_eq!(s.h.rows()[0]["resolved"], true);
}

/// The meta of a session on `model`, a sidekick attempt of `parent` when given.
fn meta_of(model: &str, parent: Option<(&str, u32)>) -> SessionMeta {
    SessionMeta {
        created_at: "2026-11-09T10:00:00Z".parse().unwrap(),
        cwd: PathBuf::from("/tmp"),
        project_root: PathBuf::from("/tmp"),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: model.into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: parent.map(|(s, t)| fusor_protocol::ParentRef {
            session: s.into(),
            task: fusor_protocol::task::TaskId(t),
            attempt: 1,
        }),
        role: if parent.is_some() {
            fusor_protocol::AgentRole::Sidekick
        } else {
            fusor_protocol::AgentRole::Lead
        },
        approve_exec_config: false,
    }
}

/// Writes `SessionStarted` and the events into the session's log.
fn write_events(dir: &Path, id: &str, meta: &SessionMeta, events: Vec<LogEvent>) {
    let t0: Timestamp = "2026-11-09T10:00:00Z".parse().unwrap();
    let mut lines = String::new();
    let all = std::iter::once(LogEvent::SessionStarted { meta: meta.clone() }).chain(events);
    for (seq, event) in all.enumerate() {
        let record = LogRecord {
            seq: seq as u64,
            ts: t0,
            schema: SCHEMA_VERSION,
            event,
        };
        lines.push_str(&serde_json::to_string(&record).unwrap());
        lines.push('\n');
    }
    fs::write(dir.join("sessions").join(id).join("log.jsonl"), lines).unwrap();
}

fn model_turn(model: &str, cost: Decimal) -> LogEvent {
    LogEvent::ModelTurn {
        draft: None,
        model: model.into(),
        request: RequestMeta {
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H1,
            max_tokens: Some(64_000),
            prefix: BlobRef {
                sha256: "a".repeat(64),
                len: 100,
            },
            message_count: 1,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "working".into(),
                extra: Default::default(),
            }],
        },
        usage: Usage {
            input: 1000,
            output: 200,
            ..Usage::default()
        },
        cost_usd: cost,
        stop: StopReason::ToolUse,
        duration_ms: 1_000,
        billing: None,
        compaction: None,
    }
}

#[test]
fn the_eval_sum_leaves_marked_records_out() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let meta = meta_of("claude-opus-5-5", None);
    let (id, _lock) = store.create_session(&meta).unwrap();
    let model = &meta.model.model;
    let mark = Some(fusor_protocol::Billing::Plan);
    let mut marked = model_turn(model, Decimal::new(999, 2));
    if let LogEvent::ModelTurn { billing, .. } = &mut marked {
        *billing = mark;
    }
    let failed = |name| LogEvent::ProviderError {
        class: fusor_protocol::ErrorClass::Overloaded,
        attempt: 1,
        model: Some(meta_of(name, None).model),
        usage: Some(Usage {
            input: 50_000,
            ..Usage::default()
        }),
        message: None,
        billing: mark,
        compaction: None,
    };
    let cost = Decimal::new(25, 2);
    let events = vec![
        model_turn(model, cost),
        marked,
        failed(model),
        failed("no-such-model"),
    ];
    write_events(dir.path(), &id.to_string(), &meta, events);
    assert_eq!(logged_spend(dir.path()), Some(cost));
}

#[test]
fn logged_spend_includes_each_metered_critic_attempt_once() {
    use fusor_protocol::critic::Outcome;

    let dir = TempDir::new().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let meta = meta_of("claude-opus-5-5", None);
    let (id, _lock) = store.create_session(&meta).unwrap();
    let receipt = |request, cost_usd: Option<Decimal>, billing| LogEvent::CriticFinished {
        request,
        usage: cost_usd.map(|_| Usage::default()),
        cost_usd,
        billing,
        duration_ms: 100,
        outcome: if request == 2 {
            Outcome::Failure("connection dropped".into())
        } else {
            Outcome::Findings(vec![])
        },
        closed: request != 2,
    };
    let failed = receipt(2, Some(Decimal::new(1, 2)), None);
    let mut events = vec![
        model_turn(&meta.model.model, Decimal::new(25, 2)),
        failed.clone(),
        failed,
        receipt(5, Some(Decimal::new(3, 2)), None),
        receipt(7, None, Some(fusor_protocol::Billing::Plan)),
    ];
    write_events(dir.path(), &id.to_string(), &meta, events.clone());
    assert_eq!(logged_spend(dir.path()), Some(Decimal::new(29, 2)));
    events.push(receipt(9, None, None));
    write_events(dir.path(), &id.to_string(), &meta, events);
    assert_eq!(logged_spend(dir.path()), None);
}

fn pending_critic(id: &str, blob: &BlobRef, access: fusor_protocol::Access) -> LogEvent {
    use fusor_protocol::critic::{Depth, Limits, Request, RoundKey, Work};

    LogEvent::CriticRequested {
        request: Box::new(Request {
            key: RoundKey {
                lead_session: id.to_string(),
                work: Work::Request { seq: 1, block: 0 },
                round: 1,
            },
            attempt: 1,
            revision: None,
            depth: Depth::Diff,
            limits: Limits::default(),
            context_percent: 75,
            window: 128000,
            effort: Effort::High,
            model: ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6.3-astra".into(),
            },
            route: "openai".into(),
            access,
            omissions: String::new(),
            partial: false,
            instructions: blob.clone(),
            message: blob.clone(),
            content_sha256: blob.sha256.clone(),
            evidence_sha256: blob.sha256.clone(),
            checks: Default::default(),
        }),
    }
}

#[test]
fn eval_reports_known_charges_after_an_interrupted_critic_request() {
    check_interrupted_critic(
        fusor_protocol::critic::Work::Request { seq: 1, block: 0 },
        false,
    );
}

#[test]
fn eval_keeps_partial_spend_for_a_task_before_and_after_crash_recovery() {
    for recovered in [false, true] {
        check_interrupted_critic(
            fusor_protocol::critic::Work::Task(fusor_protocol::task::TaskId(1)),
            recovered,
        );
    }
}

fn check_interrupted_critic(work: fusor_protocol::critic::Work, recovered: bool) {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t1", repo.path(), &sha, &["true"])]);
    let sessions = h.path("sessions-template");
    session_store_with_turn(&sessions, Decimal::new(25, 2));
    let store = std::sync::Arc::new(SessionStore::open(&sessions).unwrap());
    let id = store.latest_lead().unwrap().unwrap();
    let lock = store.lock_session(&id).unwrap().unwrap();
    let blob = store.put_blob(&lock, b"private").unwrap();
    let mut pending = pending_critic(&id.to_string(), &blob, fusor_protocol::Access::Metered);
    if let LogEvent::CriticRequested { request } = &mut pending {
        request.key.work = work;
    }
    let request = store.append(&lock, &pending).unwrap();
    store
        .append(
            &lock,
            &LogEvent::CriticFinished {
                request,
                usage: Some(Usage::default()),
                cost_usd: Some(Decimal::new(4, 2)),
                billing: None,
                duration_ms: 8,
                outcome: fusor_protocol::critic::Outcome::Failure("dropped".into()),
                closed: false,
            },
        )
        .unwrap();
    let LogEvent::CriticRequested { mut request } = pending else {
        unreachable!()
    };
    request.attempt = 2;
    let retry = store
        .append(&lock, &LogEvent::CriticRequested { request })
        .unwrap();
    drop(lock);
    if recovered {
        let lead = fusor_agent::CreatedSession::reopen(&store, &id).unwrap();
        lead.task_critic(store.clone(), Default::default(), true)
            .unwrap();
        assert!(store.read_log(&id).unwrap().iter().any(|r| matches!(
            r.event, LogEvent::CriticFinished {request, cost_usd: None, ..} if request == retry
        )));
    }
    h.run(
        &[],
        &[
            ("STUB_BAD_OUTPUT", "1"),
            ("STUB_SESSIONS_FROM", sessions.to_str().unwrap()),
        ],
    );
    let row = &h.rows()[0];
    assert_eq!(row["cost_usd"], Value::Null);
    assert_eq!(row["known_cost_usd"], 0.29, "{row}");
    let summary = h.summary();
    assert_eq!(summary["known_cost_usd"], 0.29);
    assert_eq!(summary["total_cost_usd"], Value::Null);
    assert_eq!(summary["mean_cost_usd"], Value::Null);
}

#[test]
fn logged_spend_is_unknown_only_for_unreceipted_metered_requests() {
    use fusor_protocol::Access;
    let dir = TempDir::new().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let meta = meta_of("claude-opus-5-5", None);
    let (id, lock) = store.create_session(&meta).unwrap();
    let blob = store.put_blob(&lock, b"private").unwrap();
    drop(lock);
    let cost = Decimal::new(25, 2);
    for (access, expected) in [(Access::Metered, None), (Access::Plan, Some(cost))] {
        write_events(
            dir.path(),
            &id.to_string(),
            &meta,
            vec![
                model_turn(&meta.model.model, cost),
                pending_critic(&id.to_string(), &blob, access),
            ],
        );
        assert_eq!(logged_spend(dir.path()), expected);
    }
}

#[test]
fn logged_spend_sums_lead_and_child_sessions() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    // An older lead session, which the latest lead's spend leaves out.
    let old = meta_of("claude-opus-5-5", None);
    let (old_id, l) = store.create_session(&old).unwrap();
    drop(l);
    write_events(
        dir.path(),
        &old_id.to_string(),
        &old,
        vec![model_turn("claude-opus-5-5", d("9"))],
    );
    let lead = meta_of("claude-opus-5-5", None);
    let (lead_id, lock) = store.create_session(&lead).unwrap();
    let lead_name = lead_id.to_string();
    let mut children = Vec::new();
    for (t, cost) in [(1, "0.002"), (2, "0.003")] {
        let m = meta_of("claude-haiku-5-5", Some((&lead_name, t)));
        let (id, l) = store.create_child_session(&lock, &m).unwrap();
        drop(l);
        // A billed failed attempt, from an old log for t1 and after a switch for t2.
        let failed = LogEvent::ProviderError {
            class: fusor_protocol::ErrorClass::Overloaded,
            attempt: 1,
            model: (t == 2).then(|| meta_of("claude-sonnet-5-5", None).model),
            usage: Some(Usage {
                input: 50_000,
                ..Usage::default()
            }),
            message: None,
            billing: None,
            compaction: None,
        };
        write_events(
            dir.path(),
            &id.to_string(),
            &m,
            vec![model_turn("claude-haiku-5-5", d(cost)), failed],
        );
        children.push(id);
    }
    drop(lock);
    write_events(
        dir.path(),
        &lead_name,
        &lead,
        vec![model_turn("claude-opus-5-5", d("0.010"))],
    );
    // 0.010 + 0.002 + 0.003, and 50,000 input tokens each at $0.10 and $2 per million.
    assert_eq!(logged_spend(dir.path()), Some(d("0.120")));
}

#[test]
fn results_record_approve_exec_config() {
    let (repo, sha) = fixture_repo();
    let h = Harness::new(&[local_task("t", repo.path(), &sha, &["true"])]);
    h.run(&["--approve-exec-config"], &[]);
    let args = h.recorded("args");
    assert!(args.lines().any(|a| a == "--approve-exec-config"), "{args}");
    let rows = h.rows();
    assert!(
        rows.iter().all(|r| r["approve_exec_config"] == true),
        "{rows:?}"
    );

    let h = Harness::new(&[local_task("t", repo.path(), &sha, &["true"])]);
    h.run(&[], &[]);
    let args = h.recorded("args");
    assert!(!args.contains("--approve-exec-config"), "{args}");
    assert!(h.rows().iter().all(|r| r["approve_exec_config"] == false));
}
