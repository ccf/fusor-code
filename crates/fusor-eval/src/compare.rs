//! `fusor-eval compare`: every arm of an arms file over the same tasks, with repeats.
//!
//! For each repeat and task the arms run one after another, in an order shuffled by a
//! recorded seed, so a slow hour at a provider falls on every arm. Each arm and repeat has a
//! directory of its own, `<arm>/repeat-<k>/`, for logs and SWE-bench predictions; an arm's
//! rows from every repeat go in `<arm>/results.jsonl`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fusor_protocol::Timestamp;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::arms::{Arm, ArmsFile};
use crate::results::{ResultRow, summarize, write_atomic, write_results};
use crate::runner::{
    AgentSpec, ArmRunner, Bench, RunOutcome, Sidekick, install_signal_handlers, interrupted,
    outcome_text,
};

/// The settings of one `fusor-eval compare`.
pub struct CompareConfig {
    pub tasks: PathBuf,
    /// Where `arms` was read from: its binaries' paths are relative to this file.
    pub arms_path: PathBuf,
    pub arms: ArmsFile,
    pub permissions: PathBuf,
    pub out: PathBuf,
    pub limit: Option<usize>,
    pub repeats: u32,
    /// Orders the arms within each task.
    pub seed: u64,
    pub task_timeout: Duration,
    pub task_budget_usd: Decimal,
    /// No task starts if it could take the known spend past this.
    pub run_budget_usd: Decimal,
    pub python: String,
}

struct ArmRun<'a> {
    runner: ArmRunner<'a>,
    dir: PathBuf,
    /// The rows of each repeat, in task order.
    repeats: Vec<Vec<ResultRow>>,
}

impl ArmRun<'_> {
    fn repeat_dir(&self, repeat: usize) -> PathBuf {
        self.dir.join(format!("repeat-{}", repeat + 1))
    }

    fn write(&self) -> Result<(), String> {
        let path = self.dir.join("results.jsonl");
        write_results(&path, &self.repeats.concat())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
}

/// Runs the comparison. A signal or the spending ceiling stops it early: the rows so far and
/// the summaries are still written, and each summary says why it stopped.
pub fn compare(cfg: &CompareConfig) -> Result<RunOutcome, String> {
    install_signal_handlers();
    let mut bench = Bench::load(&cfg.tasks, cfg.limit, &cfg.permissions, &cfg.python)?;
    let base = cfg.arms_path.parent().unwrap_or(Path::new(""));
    let specs = cfg
        .arms
        .arms
        .iter()
        .map(|arm| arm_spec(cfg, &bench, arm, base))
        .collect::<Result<Vec<_>, _>>()?;
    let record = record(cfg, &bench)?;

    if fs::read_dir(&cfg.out).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!(
            "{} is not empty; use a new --out directory",
            cfg.out.display()
        ));
    }
    bench.load_dataset()?;
    fs::create_dir_all(&cfg.out).map_err(|e| format!("cannot make {}: {e}", cfg.out.display()))?;
    write_json(&cfg.out.join("arms.json"), &record)?;

    let stamp = Timestamp::now().eval_stamp();
    let run_id = |arm: &str, repeat: usize| format!("fusor-eval-{arm}-{stamp}-r{}", repeat + 1);
    let mut runs: Vec<ArmRun> = specs
        .into_iter()
        .zip(&cfg.arms.arms)
        .map(|((spec, container_bin), arm)| ArmRun {
            dir: cfg.out.join(&arm.name),
            runner: ArmRunner::new(&bench, &arm.name, spec, container_bin),
            repeats: Vec::new(),
        })
        .collect();
    let total = u64::from(cfg.repeats) * (bench.tasks.len() * runs.len()) as u64;
    let (mut done, mut spent, mut over) = (0u64, Decimal::ZERO, false);
    'run: for repeat in 0..cfg.repeats as usize {
        for run in &mut runs {
            run.repeats.push(Vec::new());
        }
        for (index, task) in bench.tasks.iter().enumerate() {
            for i in arm_order(cfg, repeat, &task.id) {
                if interrupted() {
                    break 'run;
                }
                over = spent
                    .checked_add(cfg.task_budget_usd)
                    .is_none_or(|most| most > cfg.run_budget_usd);
                if over {
                    eprintln!(
                        "fusor-eval: stopping: ${spent} spent, and another task could pass the \
                         ${} ceiling",
                        cfg.run_budget_usd
                    );
                    break 'run;
                }
                let run = &mut runs[i];
                let arm = run.runner.arm;
                let mut row =
                    run.runner
                        .run_task(index, &run_id(arm, repeat), &run.repeat_dir(repeat))?;
                row.repeat = Some(repeat as u32 + 1);
                // An unknown cost counts as a full task budget, or what is known if more.
                spent = spent.saturating_add(row.cost_usd.unwrap_or_else(|| {
                    cfg.task_budget_usd
                        .max(row.known_cost_usd.unwrap_or_default())
                }));
                settle(&mut row);
                done += 1;
                eprintln!(
                    "fusor-eval: [{done}/{total}] {arm} repeat {} {}: {}; ${spent} of ${} spent",
                    repeat + 1,
                    task.id,
                    outcome_text(&row),
                    cfg.run_budget_usd
                );
                run.repeats[repeat].push(row);
                run.write()?;
            }
        }
    }

    for run in &mut runs {
        for repeat in 0..run.repeats.len() {
            let dir = run.repeat_dir(repeat);
            let id = run_id(run.runner.arm, repeat);
            run.runner.grade(&mut run.repeats[repeat], &id, &dir);
            run.repeats[repeat].iter_mut().for_each(settle);
        }
    }
    // Read after grading, which a signal also stops.
    let stopped = if interrupted() {
        Some("interrupted")
    } else {
        over.then_some("run_budget")
    };
    let mut summaries = Vec::new();
    for run in &runs {
        fs::create_dir_all(&run.dir)
            .map_err(|e| format!("cannot make {}: {e}", run.dir.display()))?;
        run.write()?;
        let mut s = summarize(run.runner.arm, &run.repeats.concat(), Timestamp::now());
        s["repeats"] = json!(cfg.repeats);
        s["stopped"] = json!(stopped);
        write_json(&run.dir.join("summary.json"), &s)?;
        summaries.push(s);
    }
    Ok(RunOutcome {
        summary: Value::Array(summaries),
        interrupted: stopped.is_some(),
    })
}

/// A run that left something for a person, such as a held landing, did not finish the task,
/// whatever a grader makes of the tree it left.
fn settle(row: &mut ResultRow) {
    if row.needs_you == Some(true) {
        row.resolved = false;
    }
}

/// The order the arms run in for one task and repeat: sorted by a hash of the seed, the
/// repeat, the task and the arm.
fn arm_order(cfg: &CompareConfig, repeat: usize, task: &str) -> Vec<usize> {
    let mut order: Vec<usize> = (0..cfg.arms.arms.len()).collect();
    order.sort_by_cached_key(|&i| {
        let name = &cfg.arms.arms[i].name;
        Sha256::digest(format!("{}\n{repeat}\n{task}\n{name}", cfg.seed)).to_vec()
    });
    order
}

/// How `arm` launches its agents, and its container build.
fn arm_spec(
    cfg: &CompareConfig,
    bench: &Bench,
    arm: &Arm,
    base: &Path,
) -> Result<(AgentSpec, Option<PathBuf>), String> {
    let at = |e: String| format!("arm {:?}: {e}", arm.name);
    let find =
        |p: &str| fs::canonicalize(base.join(p)).map_err(|e| at(format!("cannot find {p}: {e}")));
    let bin = if Path::new(&arm.fusor_bin).components().count() > 1 {
        find(&arm.fusor_bin)?.to_string_lossy().into_owned()
    } else {
        arm.fusor_bin.clone()
    };
    let container_bin = arm.container_fusor_bin.as_deref().map(find).transpose()?;
    if bench.dataset.is_some() && container_bin.is_none() {
        return Err(at("SWE-bench tasks need `container_fusor_bin`".into()));
    }
    // Without its key every task of the arm would fail, and only that arm's.
    if let Some(key) = arm
        .keys
        .iter()
        .find(|k| bench.host.get(**k).is_none_or(String::is_empty))
    {
        return Err(at(format!("{key} is not set")));
    }
    let sidekick = arm
        .sidekick_model
        .clone()
        .zip(arm.level.clone())
        .map(|(model, level)| Sidekick { model, level });
    let spec = AgentSpec {
        bin,
        model: arm.model.clone(),
        effort: arm.effort.clone(),
        profile: bench.profile.clone(),
        timeout: cfg.task_timeout,
        budget_usd: cfg.task_budget_usd,
        // Landing is the supervisor's, and only a run with a sidekick has one.
        land_in_place: sidekick.is_some(),
        sidekick,
        // Off by name, so no saved choice can add one.
        critic_model: Some("none".into()),
        keys: arm.keys.clone(),
        approve_exec_config: false,
    };
    Ok((spec, container_bin))
}

/// `arms.json` in the output: what was run, as written in the arms file with its models
/// resolved, and what is needed to run it again.
fn record(cfg: &CompareConfig, bench: &Bench) -> Result<Value, String> {
    let manifest =
        fs::read(&cfg.tasks).map_err(|e| format!("cannot read {}: {e}", cfg.tasks.display()))?;
    let sha: String = Sha256::digest(&manifest)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut v = serde_json::to_value(&cfg.arms).expect("an arms file serializes");
    v["repeats"] = json!(cfg.repeats);
    v["seed"] = json!(cfg.seed);
    v["tasks"] = json!(bench.tasks.iter().map(|t| &t.id).collect::<Vec<_>>());
    v["tasks_sha256"] = json!(sha);
    v["task_budget_usd"] = json!(cfg.task_budget_usd.to_string());
    v["run_budget_usd"] = json!(cfg.run_budget_usd.to_string());
    v["host_arch"] = json!(std::env::consts::ARCH);
    Ok(v)
}

fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(v).expect("a value serializes") + "\n";
    write_atomic(path, text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
}
