use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use fusor_eval::manifest::MAX_TIMEOUT_S;
use fusor_eval::runner::{RunConfig, run};
use rust_decimal::Decimal;

/// The exit code after a signal stopped the run.
const INTERRUPTED: u8 = 130;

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
    /// The lead model, passed to every task.
    #[arg(long, default_value = "claude-opus-5-5")]
    model: String,
    /// Reasoning effort, passed to every task.
    #[arg(long, default_value = "medium",
          value_parser = ["low", "medium", "high", "xhigh", "max"])]
    effort: String,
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

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Self::LeadOnly => "lead-only",
        }
    }
}

fn main() -> ExitCode {
    let Command::Run(a) = Cli::parse().command;
    // A path with a directory part is made absolute, since the agent runs in the clone.
    let fusor_bin = if a.fusor_bin.components().count() > 1 {
        match std::fs::canonicalize(&a.fusor_bin) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("fusor-eval: cannot find {}: {e}", a.fusor_bin.display());
                return ExitCode::from(2);
            }
        }
    } else {
        a.fusor_bin
    };
    let cfg = RunConfig {
        tasks: a.tasks,
        arm: a.arm.name().to_owned(),
        permissions: a.permissions,
        out: a.out,
        fusor_bin: fusor_bin.to_string_lossy().into_owned(),
        container_fusor_bin: a.container_fusor_bin,
        limit: a.limit,
        task_timeout: Duration::from_secs(a.task_timeout_s),
        task_budget_usd: a.task_budget_usd,
        model: a.model,
        effort: a.effort,
    };
    match run(&cfg) {
        Ok(outcome) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome.summary).expect("a summary serializes")
            );
            if outcome.interrupted {
                ExitCode::from(INTERRUPTED)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("fusor-eval: {e}");
            ExitCode::FAILURE
        }
    }
}
