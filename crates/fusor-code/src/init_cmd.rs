//! `fusor init` shares the configured pair, even before the first commit.
use std::io::{self, IsTerminal, Write as _};
use std::path::Path;
use std::process::Command;

use fusor_config::{ConfigPaths, MergedSettings, Scope};
use fusor_secrets::Scanner;
use fusor_tui::shown_safely;

use crate::config_cmd::{Options, Resolution, Trust, report_settings};
use crate::{Launch, exit, first_run, launch, repo_settings};

const LOCAL: &str = ".fusor/settings.local.json";

/// An index-only query, with no worktree refresh, hooks, optional writes or
/// inherited index redirection. Delegation's UserRepo requires a first commit.
fn tracked(root: &Path) -> Result<bool, String> {
    if root.join(".git").exists() {
        let out = Command::new("git")
            .current_dir(root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "ls-files",
                "--cached",
                "-z",
                "--",
                LOCAL,
            ])
            .output()
            .map_err(|e| format!("Cannot check whether {LOCAL} is tracked. {e}"))?;
        if out.status.success() {
            return Ok(!out.stdout.is_empty());
        }
    }
    Err("fusor init requires a Git repository with a readable index.".into())
}

pub fn run(yes: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let store = match first_run::load_store(paths) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("fusor: {e}");
            return exit::UNTRUSTED;
        }
    };
    let lookup = store.lookup(&paths.project_root);
    if !lookup.is_tree() && lookup.rules().is_none() {
        eprintln!(
            "fusor: This folder is not trusted. Review it and run `fusor trust` before `fusor init`."
        );
        return exit::UNTRUSTED;
    }
    if !yes && !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        eprintln!(
            "fusor: init needs a terminal to confirm changes. Use `fusor init --yes` to write without prompting."
        );
        return exit::USAGE;
    }
    if let Err(e) = repo_settings::check_targets(paths) {
        eprintln!("fusor: {}", shown_safely(&e));
        return exit::FAILED;
    }
    let (how, settings, report) = report_settings(paths, &launch.fs, Some(&store), None);
    if !matches!(how, Trust::Listed(_) | Trust::Remembered(_)) {
        eprintln!(
            "fusor: This folder gained rules since you trusted it. Review them and run `fusor trust` before `fusor init`."
        );
        return exit::UNTRUSTED;
    }
    let (keys, scanner) = launch::keys_and_scanner(&launch);
    let target = paths.project_root.join(".fusor/settings.json");
    if let Some((_, problem)) = report.file_errors.iter().find(|(file, _)| *file == target) {
        eprintln!(
            "fusor: Left .fusor/settings.json alone. {}",
            safe(problem, &scanner)
        );
        return exit::FAILED;
    }
    let roles = Resolution::new(&launch, &settings, &Options::default(), &keys, &scanner);
    match share(paths, &settings, roles, &scanner, yes) {
        Ok(()) => exit::OK,
        Err(e) => {
            eprintln!("fusor: {}", safe(&e, &scanner));
            exit::FAILED
        }
    }
}

fn share(
    paths: &ConfigPaths,
    settings: &MergedSettings,
    roles: Resolution,
    scanner: &Scanner,
    yes: bool,
) -> Result<(), String> {
    let already_tracked = tracked(&paths.project_root)?;
    for (_, reason) in roles.skipped.reasons() {
        eprintln!("fusor: {}", safe(reason, scanner));
    }
    let (lead, sidekick) = (roles.lead?, roles.sidekick?);
    if lead.check.is_some() || sidekick.check.is_some() {
        eprintln!("fusor: Model availability on your ChatGPT plan is checked at launch.");
    }
    for role in [&lead, &sidekick] {
        if let Some(reason) = &role.error {
            eprintln!(
                "fusor: {} {}.",
                safe(&role.full(), scanner),
                safe(reason, scanner)
            );
        }
    }
    let choices = repo_settings::Choices {
        lead: lead.full(),
        sidekick: sidekick.full(),
        pair_effort: settings.sidekick_effort().map(|s| s.value),
        level: Some(
            settings
                .profile_level()
                .and_then(|s| s.parse().ok())
                .unwrap_or_default(),
        ),
    };
    let preview = choices.preview(paths, scanner)?;
    let target = safe(
        &paths
            .project_root
            .join(".fusor/settings.json")
            .display()
            .to_string(),
        scanner,
    );
    eprintln!("Share in {target}");
    for line in preview.lines() {
        eprintln!("  {}", safe(line, scanner));
    }
    eprintln!("Ensure .gitignore contains /{LOCAL}.");
    if already_tracked {
        eprintln!("{LOCAL} is already tracked. An ignore entry cannot untrack it.");
    }
    if settings
        .sources
        .values()
        .any(|(scope, _)| *scope == Scope::FusorLocal)
    {
        eprintln!("{LOCAL} takes precedence over shared settings on the next launch.");
    }
    if !yes {
        eprint!("Write these settings? [y/N] ");
        let mut answer = String::new();
        io::stderr()
            .flush()
            .and_then(|()| io::stdin().read_line(&mut answer))
            .map_err(|e| format!("Cannot read confirmation. {e}"))?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            eprintln!("Nothing written.");
            return Ok(());
        }
    }
    preview.save(paths)?;
    eprintln!("Saved {target}. Checked .gitignore.");
    Ok(())
}

fn safe(text: &str, scanner: &Scanner) -> String {
    shown_safely(&scanner.redact(text).text)
}
