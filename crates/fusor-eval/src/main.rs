use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};
use fusor_eval::manifest::MAX_TIMEOUT_S;
use fusor_eval::runner::{INTERRUPTED_EXIT, RunConfig, run};
use fusor_protocol::ProviderId;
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

/// The lead model when `--model` names none.
const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// The full model id for `--model`, as `fusor -p` resolves it: an alias's override
/// variable comes from the user-level settings `env`, then this process's environment.
/// `default` and `opusplan` give the default.
fn lead_model(model: &str) -> Result<String, ModelRefError> {
    let env: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let fs = StdFs::new(&env);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let paths = ConfigPaths::from_env(&env, &cwd, &fs);
    // Untrusted: no repo file is read, only user-level and managed ones.
    let (settings, _) = load_settings(&paths, &fs, TrustState::Untrusted, None);
    let lookup = |var: &str| settings.user_env(var).or_else(|| env.get(var).cloned());
    Ok(match choose_ref(model, &lookup)? {
        // Keep the harness's bare Claude IDs. Qualify other IDs so the child
        // cannot reinterpret a literal Anthropic override such as `astra`.
        Chosen::Model { model: m, .. }
            if m.provider == ProviderId::Anthropic
                && m.model.starts_with("claude-")
                && !m.model.contains(':')
                && !model.contains(':') =>
        {
            m.model
        }
        Chosen::Model { model, .. } => model.to_string(),
        Chosen::Default => DEFAULT_MODEL.to_owned(),
        Chosen::OpusPlan => {
            eprintln!("fusor-eval: {}", opusplan_note(DEFAULT_MODEL));
            DEFAULT_MODEL.to_owned()
        }
    })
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
            Self::LeadOnly => fusor_eval::runner::LEAD_ONLY,
        }
    }
}

fn main() -> ExitCode {
    let Command::Run(a) = Cli::parse().command;
    // A path with a directory part is made absolute, since commands run elsewhere: the agent
    // in the clone, the harness in the output directory. A bare name is looked up on PATH.
    let absolute = |p: PathBuf| {
        if p.components().count() > 1 {
            std::fs::canonicalize(&p).map_err(|e| {
                eprintln!("fusor-eval: cannot find {}: {e}", p.display());
                ExitCode::from(2)
            })
        } else {
            Ok(p)
        }
    };
    let fusor_bin = match absolute(a.fusor_bin) {
        Ok(p) => p,
        Err(code) => return code,
    };
    // Absolute but not canonical: a venv's `bin/python` is a symlink, and resolving it would
    // leave the venv and the swebench installed in it.
    let python = if a.python.components().count() > 1 {
        match std::path::absolute(&a.python) {
            Ok(p) if p.exists() => p,
            _ => {
                eprintln!("fusor-eval: cannot find {}", a.python.display());
                return ExitCode::from(2);
            }
        }
    } else {
        a.python
    };
    let model = match lead_model(&a.model) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("fusor-eval: {e}");
            return ExitCode::from(2);
        }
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
        python: python.to_string_lossy().into_owned(),
        model,
        effort: a.effort,
        approve_exec_config: a.approve_exec_config,
    };
    match run(&cfg) {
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
        Err(e) => {
            eprintln!("fusor-eval: {e}");
            ExitCode::FAILURE
        }
    }
}
