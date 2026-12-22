//! `fusor init` shares the configured models, even before the first commit.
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
    let pair = [
        (AgentRole::Lead, &roles.skipped.lead),
        (AgentRole::Sidekick, &roles.skipped.sidekick),
    ]
    .into_iter()
    .flat_map(|(role, reasons)| settings.model_choices(role).zip(reasons));
    for (choice, reason) in pair.chain(settings.critic_choices().zip(&roles.skipped_critic)) {
        // Shared choices are explained by the preview and result below.
        if choice.scope == Scope::FusorLocal {
            eprintln!("fusor: {}", safe(reason, scanner));
        }
    }
    let resolved = [
        ("", roles.lead.as_ref().ok()),
        ("", roles.sidekick.as_ref().ok()),
        ("Critic ", roles.critic.as_ref().ok()),
    ];
    if resolved
        .iter()
        .any(|(_, role)| role.is_some_and(|role| role.check.is_some()))
    {
        eprintln!("fusor: Model availability on your ChatGPT plan is checked at launch.");
    }
    for (label, role) in resolved {
        if let Some(role) = role
            && let Some(reason) = &role.error
        {
            eprintln!(
                "fusor: {label}{} {}.",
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
        // Share the instruction to choose, not the model it picks today.
        (
            &roles.skipped_critic,
            roles.critic.map(|r| {
                let choice = r
                    .automatic
                    .as_ref()
                    .map_or_else(|| r.full(), |_| "auto".into());
                (choice, r.source)
            }),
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

    /// A trusted Git project whose personal settings choose a critic.
    fn with_critic() -> (
        tempfile::TempDir,
        Launch,
        Resolution,
        std::sync::Arc<Scanner>,
    ) {
        let (dir, paths, fs) = first_run::tests::project();
        let root = &paths.project_root;
        assert!(
            Command::new("git")
                .args(["init", "--quiet"])
                .arg(root)
                .status()
                .unwrap()
                .success()
        );
        let personal = r#"{"critic":{"model":"auto","rounds":2}}"#;
        fs::create_dir_all(&paths.fusor_dir).unwrap();
        fs::write(paths.fusor_dir.join("settings.json"), personal).unwrap();
        let mut store = first_run::load_store(&paths).unwrap();
        store.remember(root, &Default::default()).unwrap();
        let (_, settings, _) = report_settings(&paths, &fs, Some(&store), &mut None);
        let launch = Launch {
            paths,
            fs,
            env: [("ANTHROPIC_API_KEY".into(), "sk-ant-test-key".into())].into(),
        };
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
        (dir, launch, roles, scanner)
    }

    #[test]
    fn cancelling_a_critic_choice_writes_nothing_and_confirming_saves_auto() {
        for confirmed in [false, true] {
            let (_dir, launch, roles, scanner) = with_critic();
            let code = share(&launch, roles, &scanner, || Ok(confirmed)).unwrap();
            assert_eq!(code, exit::OK);
            let root = &launch.paths.project_root;
            assert_eq!(root.join(".fusor").exists(), confirmed);
            assert_eq!(root.join(".gitignore").exists(), confirmed);
            if confirmed {
                let saved = fs::read(root.join(".fusor/settings.json")).unwrap();
                let doc: serde_json::Value = serde_json::from_slice(&saved).unwrap();
                assert_eq!(doc["critic"], serde_json::json!({"model":"auto"}));
            }
        }
    }

    #[test]
    fn cancelling_leaves_existing_settings_and_ignore_rules_as_they_were() {
        use std::os::unix::fs::PermissionsExt;

        for confirmed in [false, true] {
            let (_dir, launch, roles, scanner) = with_critic();
            let root = &launch.paths.project_root;
            fs::create_dir(root.join(".fusor")).unwrap();
            let files = [
                (".fusor/settings.json", "{\"z\":1,\"a\": 2}", 0o640),
                (".gitignore", "target\r\n*.log", 0o604),
            ]
            .map(|(name, text, mode)| {
                let file = root.join(name);
                fs::write(&file, text).unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
                (file, text, mode)
            });
            let code = share(&launch, roles, &scanner, || Ok(confirmed)).unwrap();
            assert_eq!(code, exit::OK);
            for (file, text, mode) in files {
                assert_eq!(fs::read_to_string(&file).unwrap() == text, !confirmed);
                let now = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
                assert_eq!(now, mode, "{file:?}");
            }
        }
    }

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
