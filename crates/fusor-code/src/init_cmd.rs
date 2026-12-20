//! `fusor init` shares the configured pair, even before the first commit.
use std::io::{self, IsTerminal, Write as _};

use fusor_config::Scope;
use fusor_protocol::AgentRole;
use fusor_secrets::Scanner;
use fusor_tui::shown_safely;

use crate::config_cmd::{Options, Purpose, Resolution, Trust, report_settings};
use crate::repo_settings::{LOCAL, tracked};
use crate::{Launch, exit, first_run, launch, repo_settings};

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
    let snapshot = match crate::carry::snapshot_fs(&launch) {
        Ok((snapshot, _)) => snapshot,
        Err(e) => {
            eprintln!("fusor: {}", shown_safely(&e));
            return exit::FAILED;
        }
    };
    let (how, settings, report) = report_settings(paths, &snapshot, Some(&store), &mut None);
    if !matches!(how, Trust::Listed(_) | Trust::Remembered(_)) {
        eprintln!(
            "fusor: This folder gained rules since you trusted it. Review them and run `fusor trust` before `fusor init`."
        );
        return exit::UNTRUSTED;
    }
    let (keys, scanner) = launch::keys_and_scanner(&launch);
    let target = paths.project_root.join(".fusor/settings.json");
    if let Some((_, problem)) = report.file_errors.iter().find(|(file, _)| *file == target) {
        let detail = repo_settings::check_settings(paths)
            .err()
            .unwrap_or_else(|| format!("Left .fusor/settings.json alone. {problem}"));
        eprintln!("fusor: {}", safe(&detail, &scanner));
        return exit::FAILED;
    }
    let roles = Resolution::new(
        &launch,
        &snapshot,
        settings,
        &Options::default(),
        &keys,
        &scanner,
        Purpose::Init,
    );
    match share(&launch, roles, &scanner, || confirm(yes)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fusor: {}", safe(&e, &scanner));
            exit::FAILED
        }
    }
}

fn confirm(yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    eprint!("Write these settings? [y/N] ");
    let mut answer = String::new();
    io::stderr()
        .flush()
        .and_then(|()| io::stdin().read_line(&mut answer))
        .map_err(|e| format!("Cannot read confirmation. {e}"))?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn share(
    launch: &Launch,
    roles: Resolution,
    scanner: &Scanner,
    confirm: impl FnOnce() -> Result<bool, String>,
) -> Result<u8, String> {
    let paths = &launch.paths;
    for line in roles.import_lines() {
        eprintln!("fusor: {}", safe(line, scanner));
    }
    if let Some(error) = roles.import_error {
        return Err(error);
    }
    let settings = &roles.settings;
    let already_tracked = tracked(&paths.project_root)?;
    for (role, reasons) in [
        (AgentRole::Lead, &roles.skipped.lead),
        (AgentRole::Sidekick, &roles.skipped.sidekick),
    ] {
        // Shared choices are explained by the preview and result below.
        if let Some((_, reason)) = settings
            .model_choices(role)
            .zip(reasons)
            .find(|(s, _)| s.scope == Scope::FusorLocal)
        {
            eprintln!("fusor: {}", safe(reason, scanner));
        }
    }
    let resolved = [roles.lead.as_ref().ok(), roles.sidekick.as_ref().ok()];
    if resolved.iter().flatten().any(|role| role.check.is_some()) {
        eprintln!("fusor: Model availability on your ChatGPT plan is checked at launch.");
    }
    for role in resolved.into_iter().flatten() {
        if let Some(reason) = &role.error {
            eprintln!(
                "fusor: {} {}.",
                safe(&role.full(), scanner),
                safe(reason, scanner)
            );
        }
    }
    let choices = repo_settings::Choices::new(
        settings,
        &roles.skipped,
        roles.lead.map(|r| (r.full(), r.source)),
        roles.sidekick.map(|r| (r.full(), r.source)),
        settings.sidekick_effort().map(|s| s.value),
        Some(
            settings
                .profile_level()
                .and_then(|s| s.parse().ok())
                .unwrap_or_default(),
        ),
    )?;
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
    if let Some(source) = roles.pending.get("lead.model") {
        eprintln!("  Lead from a {}", safe(&source.label, scanner));
    }
    for line in preview.lines() {
        eprintln!("  {}", safe(line, scanner));
    }
    preview.check_changes()?;
    eprintln!("Check Git ignore rules for {LOCAL} and add /{LOCAL} if needed.");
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
    if !confirm()? {
        eprintln!("Nothing was written.");
        return Ok(exit::OK);
    }
    // The trust record or the rules it covers may have changed while the
    // preview was on screen. Never use the original store for this decision.
    let store = match first_run::load_store(paths) {
        Ok(store) => store,
        Err(e) => {
            eprintln!("fusor: {}", safe(&e, scanner));
            return Ok(exit::UNTRUSTED);
        }
    };
    let lookup = store.lookup(&paths.project_root);
    let trusted = if let Some(accepted) = lookup.rules() {
        repo_settings::check_targets(paths)?;
        let now = fusor_config::folder_rules(paths, &launch.fs).counted();
        first_run::gained(&now, accepted).is_empty()
    } else {
        lookup.is_tree()
    };
    if !trusted {
        eprintln!(
            "fusor: Folder trust changed. Nothing was written. Review the folder and run `fusor trust`."
        );
        return Ok(exit::UNTRUSTED);
    }
    for line in preview.save(paths)? {
        eprintln!("{}", safe(&line, scanner));
    }
    Ok(exit::OK)
}

fn safe(text: &str, scanner: &Scanner) -> String {
    shown_safely(&scanner.redact(text).text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn withdrawing_trust_or_adding_an_allow_rule_while_confirming_stops_the_save() {
        for revoked in [true, false] {
            let (_dir, paths, fs) = first_run::tests::project();
            let root = &paths.project_root;
            assert!(
                Command::new("git")
                    .args(["init", "--quiet"])
                    .arg(root)
                    .status()
                    .unwrap()
                    .success()
            );
            let mut store = first_run::load_store(&paths).unwrap();
            store.remember(root, &Default::default()).unwrap();
            let (_, settings, _) = report_settings(&paths, &fs, Some(&store), &mut None);
            let launch = Launch {
                paths,
                fs,
                env: [("ANTHROPIC_API_KEY".into(), "sk-ant-test-key".into())].into(),
            };
            let root = &launch.paths.project_root;
            let (keys, scanner) = launch::keys_and_scanner(&launch);
            let roles = Resolution::new(
                &launch,
                &launch.fs,
                settings,
                &Options::default(),
                &keys,
                &scanner,
                Purpose::Init,
            );
            let code = share(&launch, roles, &scanner, || {
                if revoked {
                    fs::remove_file(launch.paths.fusor_dir.join("trust.json")).unwrap();
                } else {
                    fs::write(
                        root.join(".claude/settings.json"),
                        r#"{"permissions":{"allow":["Write"]}}"#,
                    )
                    .unwrap();
                }
                Ok(true)
            })
            .unwrap();
            assert_eq!(code, exit::UNTRUSTED);
            assert!(!root.join(".fusor").exists());
            assert!(!root.join(".gitignore").exists());
        }
    }
}
