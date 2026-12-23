//! The `fusor` command-line interface.

mod access;
mod carry;
mod config_cmd;

mod chatgpt;
mod credentials;
mod critic;
mod defaults;
mod first_run;
mod headless;
mod held;
mod history;
mod init_cmd;
mod land_cmd;
mod launch;
mod launch_plan;
mod login;
mod no_files;
mod opener;
mod output;
mod prechat;
mod repo_settings;
mod setup;
#[cfg(all(feature = "test-rig", debug_assertions))]
mod signin_rig;
mod stats;
mod trust_cmd;
mod tui_cmd;
mod update;
#[cfg(test)]
#[path = "../build.rs"]
mod version;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use fusor_config::{ConfigPaths, StdFs};

/// `fusor --version` includes the commit when its source is known.
const VERSION: &str = env!("FUSOR_VERSION");

/// Exit codes shared by every command.
pub(crate) mod exit {
    pub const OK: u8 = 0;
    pub const FAILED: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const UNTRUSTED: u8 = 3;
    pub const PAUSED: u8 = 4;
    pub const LIMIT: u8 = 5;
    pub const REFUSED: u8 = 6;
    /// The run left something for a person: a held, tree-moved or parked outcome, or a
    /// final-gate failure (Ruling 34).
    pub const NEEDS_YOU: u8 = 7;
    pub const INTERRUPTED: u8 = 130;
}

/// Fusor: a terminal coding agent where a frontier lead model delegates
/// token-heavy work to cheaper sidekick models.
#[derive(Parser)]
#[command(name = "fusor", version = VERSION, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    run: headless::RunArgs,
}

#[derive(Subcommand)]
enum Command {
    /// Trust a project (its root, found from DIR or the working directory) and everything
    /// below it, so Fusor may load its config and run in it.
    Trust {
        dir: Option<PathBuf>,
        /// Show saved paths and what each covers.
        #[arg(long, conflicts_with_all = ["dir", "forget"])]
        list: bool,
        /// Remove the saved trust for this project.
        #[arg(long)]
        forget: bool,
    },
    /// Token usage, cost and cache behaviour of a session.
    Stats {
        /// A session id, or `last` for the most recent lead session.
        session: String,
        #[arg(long)]
        json: bool,
    },
    /// Find or ask for provider keys, test each, pick the lead and sidekick pairing, and
    /// show where code will be sent.
    Setup {
        /// Never prompt: use the keys in the environment and the credentials file only.
        #[arg(long)]
        non_interactive: bool,
    },
    /// Share the current models, pair effort and level in a trusted repository.
    Init {
        /// Write the proposed settings without prompting.
        #[arg(long)]
        yes: bool,
    },
    Login(login::LoginArgs),
    Logout(login::LogoutArgs),
    /// Show effective settings, their sources and skipped configuration.
    Config {
        #[command(subcommand)]
        command: Option<ConfigCommand>,
        #[command(flatten)]
        options: config_cmd::Options,
    },
    /// This folder's landings across its sessions, addressed as `<session-tag>/L<n>`.
    Land {
        #[command(subcommand)]
        command: LandCommand,
    },
}

#[derive(Subcommand)]
enum LandCommand {
    /// List the landings and their state. Reads the journals only: it changes nothing.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Inspect a saved change, even after the folder or its Git history changed.
    Diff {
        /// `<session-tag>/L<n>`, or `L<n>` when only one session has it.
        landing: String,
    },
    /// Reconcile this folder's ended sessions, as `apply` and `revert` do first, and list the
    /// landings. It records each merge a run did not land as a held landing, and applies,
    /// reverts and lands nothing.
    Reconcile,
    /// Land a held or tree-moved landing, approving the flags that held it. A landing that
    /// this command's own reconcile records is listed, not applied: run it again to apply.
    Apply {
        /// `<session-tag>/L<n>`, or `L<n>` when only one session has it.
        landing: String,
    },
    /// Revert a landing. With none named, the newest unreverted landing, when only one
    /// session has any.
    Revert {
        /// `<session-tag>/L<n>`, or `L<n>` when only one session has it.
        landing: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Show the same report as `fusor config`.
    Report,
}

fn main() -> ExitCode {
    deny_environment_reads();
    let bare = std::env::args_os().len() == 1;
    let cli = Cli::parse();
    if cli.command.is_none() {
        // Every launch of a session, before anything else it says.
        trust_cmd::warn_about_home();
    }
    let code = match cli.command {
        Some(Command::Trust { list: true, .. }) => trust_cmd::list(),
        Some(Command::Trust {
            dir, forget: true, ..
        }) => trust_cmd::forget(dir),
        Some(Command::Trust { dir, .. }) => trust_cmd::run(dir),
        Some(Command::Stats { session, json }) => stats::run(&session, json),
        Some(Command::Setup { non_interactive }) => setup::run(non_interactive),
        Some(Command::Init { yes }) => init_cmd::run(yes),
        Some(Command::Login(args)) => args.run(),
        Some(Command::Logout(args)) => args.run(),
        Some(Command::Config { options, .. }) => config_cmd::run(options),
        Some(Command::Land { command }) => match command {
            LandCommand::List { json } => land_cmd::list(json),
            LandCommand::Diff { landing } => land_cmd::diff(&landing),
            LandCommand::Reconcile => land_cmd::reconcile(),
            LandCommand::Apply { landing } => land_cmd::apply(&landing),
            LandCommand::Revert { landing } => land_cmd::revert(landing.as_deref()),
        },
        None if cli.run.print.is_some()
            && (cli.run.continue_session || matches!(cli.run.resume, Some(None))) =>
        {
            eprintln!("fusor: to resume in -p, specify --resume <session-id>");
            exit::USAGE
        }
        None if cli.run.print.is_some() => headless::run(cli.run),
        // Ruling 68: the up-front approval is for unattended runs only.
        None if cli.run.approve_exec_config => {
            eprintln!("fusor: --approve-exec-config needs -p");
            exit::USAGE
        }
        None => tui_cmd::run(cli.run, bare),
    };
    ExitCode::from(code)
}

/// On Linux, marks the process non-dumpable, so other processes of the same user, tool
/// commands included, cannot read its memory or `/proc/<pid>/environ`, which holds the
/// provider key. macOS has no equivalent: see `docs/security-notes.md`.
fn deny_environment_reads() {
    #[cfg(target_os = "linux")]
    if let Err(e) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        eprintln!(
            "fusor: warning: could not stop other processes reading this one's environment: {e}"
        );
    }
}

/// The process environment and the config paths for a working directory.
pub(crate) struct Launch {
    pub env: BTreeMap<String, String>,
    pub fs: StdFs,
    pub paths: ConfigPaths,
}

impl Launch {
    pub fn at(cwd: &Path) -> Self {
        let env: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let fs = StdFs::new(&env);
        let paths = ConfigPaths::from_env(&env, cwd, &fs);
        Self { env, fs, paths }
    }

    /// The launch for the process's working directory.
    pub fn here() -> Result<Self, u8> {
        match std::env::current_dir() {
            Ok(cwd) => Ok(Self::at(&cwd)),
            Err(e) => {
                eprintln!("fusor: cannot read the working directory: {e}");
                Err(exit::FAILED)
            }
        }
    }
}
