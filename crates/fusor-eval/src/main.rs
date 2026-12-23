use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};
use fusor_eval::arms::load_arms;
use fusor_eval::compare::{CompareConfig, compare};
use fusor_eval::manifest::MAX_TIMEOUT_S;
use fusor_eval::runner::{INTERRUPTED_EXIT, RunConfig, RunOutcome, run};
use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::models::{Chosen, ModelRefError, choose_ref, opusplan_note};
use rust_decimal::Decimal;

/// Runs Fusor over a sample task set and records the outcome and cost of each task.
#[derive(Parser)]
#[command(name = "fusor-eval", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run every task in a manifest and write results.jsonl and summary.json.
    Run(RunArgs),
    /// Run every arm of an arms file over the same tasks, with repeats.
    Compare(CompareArgs),
}

#[derive(clap::Args)]
struct RunArgs {
    /// The task manifest (JSONL).
    #[arg(long, value_name = "FILE")]
    tasks: PathBuf,
    /// Which agent configuration runs the tasks.
    #[arg(long, value_enum)]
    arm: Arm,
    /// The permission profile: the agent's user-level settings.json, the same for every arm.
    #[arg(long, value_name = "FILE")]
    permissions: PathBuf,
    /// A new or empty directory for results, predictions and logs.
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    /// The `fusor` binary for local tasks.
    #[arg(long, value_name = "PATH", default_value = "fusor")]
    fusor_bin: PathBuf,
    /// The Linux x86_64 `fusor` build mounted into SWE-bench containers. Required when any
    /// task is a SWE-bench task.
    #[arg(long, value_name = "PATH")]
    container_fusor_bin: Option<PathBuf>,
    /// The Python that has the pinned swebench installed, for SWE-bench tasks.
    #[arg(long, value_name = "PATH", default_value = "python3")]
    python: PathBuf,
    /// Run only the first N tasks.
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
    /// Seconds before a task's agent is stopped and the task recorded as failed (at most a
    /// day).
    #[arg(long, value_name = "SECONDS", default_value_t = 3600,
          value_parser = clap::value_parser!(u64).range(1..=MAX_TIMEOUT_S))]
    task_timeout_s: u64,
    /// The most each task's agent may spend, in US dollars; passed as `--max-budget-usd`.
    #[arg(long, value_name = "USD", default_value = "10.00", value_parser = parse_budget)]
    task_budget_usd: Decimal,
    /// The lead model, passed to every task. An alias such as `fable` is resolved to its
    /// full model id first.
    #[arg(long, default_value = DEFAULT_MODEL)]
    model: String,
    /// Reasoning effort, passed to every task.
    #[arg(long, default_value = "medium",
          value_parser = ["low", "medium", "high", "xhigh", "max"])]
    effort: String,
    /// Pass `--approve-exec-config` to every agent run, so an unattended run merges and lands
    /// executable-config changes; each result row records it.
    #[arg(long)]
    approve_exec_config: bool,
}

#[derive(clap::Args)]
struct CompareArgs {
    /// The arms file (JSON): the arms, and the primary metric they are compared by.
    #[arg(long, value_name = "FILE")]
    arms: PathBuf,
    /// The task manifest (JSONL).
    #[arg(long, value_name = "FILE")]
    tasks: PathBuf,
    /// The permission profile: the agent's user-level settings.json, the same for every arm.
    #[arg(long, value_name = "FILE")]
    permissions: PathBuf,
    /// A new or empty directory for the results and logs of every arm.
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    /// How many times each arm runs each task.
    #[arg(long, value_name = "N", default_value_t = 3,
          value_parser = clap::value_parser!(u32).range(1..))]
    repeats: u32,
    /// The most the whole comparison may spend, in US dollars. No task starts if it could
    /// pass this by spending its full budget.
    #[arg(long, value_name = "USD", value_parser = parse_budget)]
    run_budget_usd: Decimal,
    /// The most each task's agent may spend, in US dollars; passed as `--max-budget-usd`.
    #[arg(long, value_name = "USD", default_value = "10.00", value_parser = parse_budget)]
    task_budget_usd: Decimal,
    /// Orders the arms within each task (default: from the clock). Recorded in arms.json.
    #[arg(long, value_name = "N")]
    seed: Option<u64>,
    /// The Python that has the pinned swebench installed, for SWE-bench tasks.
    #[arg(long, value_name = "PATH", default_value = "python3")]
    python: PathBuf,
    /// Run only the first N tasks.
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
    /// Seconds before a task's agent is stopped and the task recorded as failed (at most a
    /// day).
    #[arg(long, value_name = "SECONDS", default_value_t = 3600,
          value_parser = clap::value_parser!(u64).range(1..=MAX_TIMEOUT_S))]
    task_timeout_s: u64,
}

/// The lead model when `--model` names none.
const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// What `model` chooses, as `fusor -p` resolves it: an alias's override variable comes from
/// the Fusor `modelAliases`, then this process's environment.
fn choose(model: &str) -> Result<Chosen, ModelRefError> {
    let env: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let fs = StdFs::new(&env);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let paths = ConfigPaths::from_env(&env, &cwd, &fs);
    // Untrusted: no repo file is read, only user-level and managed ones.
    let (settings, _) = load_settings(&paths, &fs, TrustState::Untrusted, None);
    let lookup = |var: &str| settings.user_env(var).or_else(|| env.get(var).cloned());
    choose_ref(model, &lookup)
}

/// The id to pass to the agent for `m`, chosen by the name `given`.
fn agent_id(given: &str, m: ModelRef) -> String {
    // Keep the harness's bare Claude IDs. Qualify other IDs so the child
    // cannot reinterpret a literal Anthropic override such as `astra`.
    if m.provider == ProviderId::Anthropic
        && m.model.starts_with("claude-")
        && !m.model.contains(':')
        && !given.contains(':')
    {
        m.model
    } else {
        m.to_string()
    }
}

/// The full model id for `--model`. `default` and `opusplan` give the default.
fn lead_model(model: &str) -> Result<String, ModelRefError> {
    Ok(match choose(model)? {
        Chosen::Model { model: m, .. } => agent_id(model, m),
        Chosen::Default => DEFAULT_MODEL.to_owned(),
        Chosen::OpusPlan => {
            eprintln!("fusor-eval: {}", opusplan_note(DEFAULT_MODEL));
            DEFAULT_MODEL.to_owned()
        }
    })
}

/// The full id and provider of a model an arm names, which must be a model.
fn arm_model(model: &str) -> Result<(String, ProviderId), String> {
    match choose(model).map_err(|e| e.to_string())? {
        Chosen::Model { model: m, .. } => {
            let provider = m.provider;
            Ok((agent_id(model, m), provider))
        }
        Chosen::Default | Chosen::OpusPlan => Err(format!("{model:?} does not name a model")),
    }
}

fn parse_budget(s: &str) -> Result<Decimal, String> {
    let d: Decimal = s.parse().map_err(|e| format!("{e}"))?;
    if d.is_sign_negative() {
        return Err("the budget cannot be negative".into());
    }
    Ok(d)
}

#[derive(Clone, Copy, ValueEnum)]
enum Arm {
    LeadOnly,
}

fn main() -> ExitCode {
    let outcome = match Cli::parse().command {
        Command::Run(a) => run_command(a),
        Command::Compare(a) => compare_command(a),
    };
    match outcome {
        Ok(outcome) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome.summary).expect("a summary serializes")
            );
            if outcome.interrupted {
                ExitCode::from(INTERRUPTED_EXIT)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err((code, e)) => {
            eprintln!("fusor-eval: {e}");
            ExitCode::from(code)
        }
    }
}

/// The exit code for a bad argument, and for a run that failed.
const USAGE: u8 = 2;
const FAILED: u8 = 1;

fn python_path(python: PathBuf) -> Result<String, (u8, String)> {
    // Absolute but not canonical: a venv's `bin/python` is a symlink, and resolving it would
    // leave the venv and the swebench installed in it.
    let python = if python.components().count() > 1 {
        match std::path::absolute(&python) {
            Ok(p) if p.exists() => p,
            _ => return Err((USAGE, format!("cannot find {}", python.display()))),
        }
    } else {
        python
    };
    Ok(python.to_string_lossy().into_owned())
}

fn run_command(a: RunArgs) -> Result<RunOutcome, (u8, String)> {
    let Arm::LeadOnly = a.arm;
    // A path with a directory part is made absolute, since commands run elsewhere: the agent
    // in the clone, the harness in the output directory. A bare name is looked up on PATH.
    let fusor_bin = if a.fusor_bin.components().count() > 1 {
        std::fs::canonicalize(&a.fusor_bin)
            .map_err(|e| (USAGE, format!("cannot find {}: {e}", a.fusor_bin.display())))?
    } else {
        a.fusor_bin
    };
    let cfg = RunConfig {
        tasks: a.tasks,
        permissions: a.permissions,
        out: a.out,
        fusor_bin: fusor_bin.to_string_lossy().into_owned(),
        container_fusor_bin: a.container_fusor_bin,
        limit: a.limit,
        task_timeout: Duration::from_secs(a.task_timeout_s),
        task_budget_usd: a.task_budget_usd,
        python: python_path(a.python)?,
        model: lead_model(&a.model).map_err(|e| (USAGE, e.to_string()))?,
        effort: a.effort,
        approve_exec_config: a.approve_exec_config,
    };
    run(&cfg).map_err(|e| (FAILED, e))
}

fn compare_command(a: CompareArgs) -> Result<RunOutcome, (u8, String)> {
    let cfg = CompareConfig {
        arms: load_arms(&a.arms, &arm_model).map_err(|e| (USAGE, e))?,
        arms_path: a.arms,
        tasks: a.tasks,
        permissions: a.permissions,
        out: a.out,
        limit: a.limit,
        repeats: a.repeats,
        seed: a.seed.unwrap_or_else(clock_seed),
        task_timeout: Duration::from_secs(a.task_timeout_s),
        task_budget_usd: a.task_budget_usd,
        run_budget_usd: a.run_budget_usd,
        python: python_path(a.python)?,
    };
    compare(&cfg).map_err(|e| (FAILED, e))
}

fn clock_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
