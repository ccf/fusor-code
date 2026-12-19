//! `fusor config report`: what loading this directory's config skipped, refused or does
//! not support yet. In M0 this is how unsupported config is reported.

use std::fmt::Write as _;
use std::path::Path;

use fusor_config::{
    ConfigPaths, KeyRef, MergedSettings, ParseReport, ReadFs, TrustState, TrustStore, TrustView,
    load_launch_instructions, load_settings,
};
use fusor_policy::{PermissionMode, Policy, RuleError};
use serde_json::{Value, json};

use crate::launch::{folder_cost_settings, folder_loosened_mode, settings_mode};
use crate::{Launch, access, exit, first_run, headless, stats};

const PLAN_UNCHECKED: &str = "not checked: depends on your plan's model list";

enum Trust {
    Listed(TrustView),
    Remembered(TrustView),
    NewRules,
    None,
}

/// Check the stored rules against the very bytes merged into the report. Never
/// narrow a record here. A failed check also withholds the instruction view.
fn report_settings(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    store: Option<&TrustStore>,
) -> (Trust, MergedSettings, ParseReport) {
    let root = &paths.project_root;
    let mut trust = Trust::None;
    if let Some(store) = store {
        let lookup = store.lookup(root);
        let accepted = lookup
            .rules()
            .map(|rules| first_run::Accepted::new(rules.clone(), false));
        if lookup.is_tree() || accepted.is_some() {
            match first_run::load_checked(paths, fs, TrustState::Trusted, None, accepted.as_ref()) {
                Ok((settings, report)) => {
                    let trust = if lookup.is_tree() {
                        Trust::Listed(store.view())
                    } else {
                        Trust::Remembered(TrustView::run_grant_only(root))
                    };
                    return (trust, settings, report);
                }
                Err(_) => trust = Trust::NewRules,
            }
        }
    }
    let (settings, report) = load_settings(paths, fs, TrustState::Untrusted, None);
    (trust, settings, report)
}

/// Use launch's local access selection without opening a provider. A candidate
/// that needs a live list check keeps its place ahead of lower settings.
fn report_lead(
    launch: &Launch,
    settings: &MergedSettings,
    skipped: &mut headless::Skipped,
) -> Result<(headless::Models, Option<&'static str>), String> {
    let (keys, scanner) = crate::launch::keys_and_scanner(launch);
    let selection = access::for_launch(&launch.paths, &keys, &scanner, || {
        settings.openai_settings()
    })?;
    let available = selection.available(&keys);
    let prices = stats::prices(&launch.paths.fusor_dir);
    let check = |model: &fusor_protocol::ModelRef| {
        crate::launch_plan::check_candidate(model, &prices, &available)?;
        selection.check_role_offline(model, &scanner)
    };
    let models = headless::ModelChoices {
        resuming: false,
        flags: (None, None),
        settings,
        env: &launch.env,
        available: &available,
    }
    .choose_models(false, Some(&check), skipped)
    .map_err(|e| e.to_string())?;
    let model_check = if selection.uses_plan(models.lead.model.provider) {
        // Only repository models pass through the fallback check above.
        if models.lead_source.folder().is_none() {
            check(&models.lead.model)?;
        }
        Some(PLAN_UNCHECKED)
    } else {
        None
    };
    Ok((models, model_check))
}

pub fn run(as_json: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let root = &paths.project_root;
    let store = first_run::load_store(paths);
    let (how, settings, mut report) = report_settings(paths, &launch.fs, store.as_ref().ok());
    let trust_error = store.err();
    let (key, line, view) = match how {
        Trust::Listed(v) => ("listed", "yes", Some(v)),
        Trust::Remembered(v) => ("remembered", "yes (remembered)", Some(v)),
        Trust::NewRules => (
            "new rules",
            "remembered, but its settings gained rules, so no repo config was read",
            None,
        ),
        Trust::None => ("none", "no, so no repo config was read", None),
    };
    let (_, instructions) = load_launch_instructions(paths, &launch.fs, &|dir| {
        view.as_ref()
            .map_or(TrustState::Untrusted, |v| v.state_for(dir))
    });
    report.merge(instructions);
    // A launch says each of these in a line of its own; here they are listed with the rest.
    report.file_errors.extend(report.folder_skips_as_errors());
    let (mode, refused_mode) = settings_mode(&settings);
    if let Some(file) = refused_mode {
        report.refused_repo_keys.push(KeyRef {
            file: root.join(file),
            pointer: "/permissions/defaultMode".into(),
        });
    }
    let folder_mode = folder_loosened_mode(&settings);
    let policy = Policy::from_settings(
        &settings.permissions(),
        PermissionMode::from_setting(mode.as_deref()),
        false,
        root,
        &paths.home,
        &paths.fusor_dir,
    );
    let mut skipped = headless::Skipped::default();
    let chosen = report_lead(&launch, &settings, &mut skipped);
    let mut folder_cost = folder_cost_settings(&settings, false, false, true);
    for (index, setting) in settings
        .model_choices(fusor_protocol::AgentRole::Lead)
        .enumerate()
    {
        let Some(file) = setting.scope.folder_file() else {
            break;
        };
        if index < skipped.lead.len() {
            report.refused_repo_keys.push(KeyRef {
                file: setting.file.into(),
                pointer: setting.pointer.into(),
            });
        } else if chosen.is_ok() {
            let key = if setting.pointer == "/model" {
                "model"
            } else {
                "lead.model"
            };
            folder_cost.insert(0, (key, setting.value.into(), file));
            break;
        }
    }
    let (lead, model_check, model_error, source) = match chosen {
        Ok((models, check)) => (Some(models.lead), check, None, models.lead_source),
        Err(e) => (None, None, Some(e), headless::ModelSource::Default),
    };
    let unsupported_model = lead
        .as_ref()
        .and_then(|l| l.unsupported.as_ref())
        .map(|note| {
            (
                source.file().map(Path::to_path_buf).unwrap_or_default(),
                note.clone(),
            )
        });
    let attribution = settings.attribution();
    let attribution_fields = [
        (
            "commit",
            &attribution.commit,
            settings.sources.get("/attribution/commit"),
        ),
        (
            "pr",
            &attribution.pr,
            settings.sources.get("/attribution/pr"),
        ),
    ];

    if as_json {
        let mut doc = report_json(&report, &policy.invalid_rules);
        doc["project_root"] = json!(root);
        doc["trusted"] = json!(view.is_some());
        doc["trust"] = json!(key);
        doc["model"] = json!(lead.as_ref().map(|l| model_name(&l.model)));
        doc["model_1m"] = json!(lead.as_ref().is_some_and(|l| l.one_m));
        doc["model_error"] = json!(model_error);
        for (name, value, source) in attribution_fields {
            doc["attribution"][name] = json!({
                "value": value, "file": source.map(|(_, file)| file)
            });
        }
        if let Some(check) = model_check {
            doc["model_check"] = json!(check);
        }
        if let Some((file, note)) = &unsupported_model {
            doc["unsupported"]
                .as_array_mut()
                .expect("`unsupported` is a list")
                .push(json!({"file": file, "pointer": "/model", "note": note}));
        }
        doc["folder_mode"] = json!(
            folder_mode.map(|(file, mode)| json!({"file": root.join(file), "mode": mode.name()}))
        );
        doc["folder_cost_settings"] = folder_cost
            .iter()
            .map(|(name, value, file)| {
                json!({"setting": name, "value": value, "file": root.join(file)})
            })
            .collect();
        doc["trust_error"] = json!(trust_error);
        println!("{}", printed_json(&doc));
    } else {
        println!("Project root: {}", safe(&root.display()));
        println!("Trusted: {line}");
        if let Some(e) = trust_error {
            println!("Trust store: {e}");
        }
        match (&lead, &model_error) {
            (Some(lead), _) => {
                let one_m = if lead.one_m {
                    " (1M context asked for)"
                } else {
                    ""
                };
                let check = model_check.map_or_else(String::new, |s| format!(" ({s})"));
                println!("Model: {}{one_m}{check}", safe(&model_name(&lead.model)));
            }
            (None, Some(e)) => println!("Model: none, since {}", safe(e)),
            (None, None) => {}
        }
        if let Some((file, mode)) = folder_mode {
            println!(
                "Permission mode: {}, from {file} in this folder",
                mode.name()
            );
        }
        for (name, value, file) in &folder_cost {
            println!("{name}: {}, from {file} in this folder", safe(value));
        }
        for (name, value, source) in attribution_fields {
            let origin = match source {
                None => "built-in default".into(),
                Some((scope, file)) => scope.folder_file().map_or_else(
                    || safe(&file.display()),
                    |rel| format!("{rel} in this folder"),
                ),
            };
            let shown = if value.is_empty() {
                "off".into()
            } else {
                safe(&json!(value))
            };
            println!("attribution.{name}: {shown}, from {origin}");
        }
        if let Some((file, note)) = &unsupported_model {
            println!(
                "Not supported yet: {} /model: {}",
                safe(&file.display()),
                safe(note)
            );
        }
        let text = report_text(&report, &policy.invalid_rules);
        if text.is_empty() {
            println!("Nothing was skipped.");
        } else {
            print!("{text}");
        }
    }
    exit::OK
}

/// A value for the text report. A folder chooses its key names, its rules and its model, so
/// none of them reaches the terminal with a control character in it.
fn safe(value: &dyn std::fmt::Display) -> String {
    fusor_tui::ask::shown_safely(&value.to_string())
}

/// The report as JSON text. `serde_json` escapes the C0 controls and leaves DEL and the C1
/// controls as they are; here they are written as `\u` escapes too, which reads back the same.
fn printed_json(doc: &Value) -> String {
    let mut out = String::new();
    for c in format!("{doc:#}").chars() {
        if c.is_control() && c != '\n' {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// The report as text, one section per non-empty list; empty when there is nothing to say.
pub fn report_text(report: &ParseReport, invalid_rules: &[RuleError]) -> String {
    let mut out = String::new();
    let keys = |out: &mut String, title: &str, keys: &[KeyRef]| {
        if keys.is_empty() {
            return;
        }
        let _ = writeln!(out, "{title}:");
        for k in keys {
            let _ = writeln!(out, "  {} {}", safe(&k.file.display()), safe(&k.pointer));
        }
    };
    keys(&mut out, "Not supported yet (ignored)", &report.unsupported);
    keys(
        &mut out,
        "Refused in repo files (a folder cannot set endpoints, keys or commands, or loosen your permission mode)",
        &report.refused_repo_keys,
    );
    keys(&mut out, "Unknown keys (ignored)", &report.unknown_keys);
    for (file, warning) in &report.attribution_warnings {
        let _ = writeln!(out, "{}: {}", safe(&file.display()), safe(warning));
    }
    if !report.file_errors.is_empty() {
        out.push_str("Files skipped:\n");
        for (file, e) in &report.file_errors {
            let _ = writeln!(out, "  {}: {}", safe(&file.display()), safe(e));
        }
    }
    if !invalid_rules.is_empty() {
        out.push_str("Invalid permission rules (ignored):\n");
        for e in invalid_rules {
            let _ = writeln!(out, "  {}", safe(e));
        }
    }
    out
}

pub fn report_json(report: &ParseReport, invalid_rules: &[RuleError]) -> Value {
    let keys = |keys: &[KeyRef]| -> Value {
        keys.iter()
            .map(|k| json!({"file": k.file, "pointer": k.pointer}))
            .collect()
    };
    json!({
        "unsupported": keys(&report.unsupported),
        "refused_repo_keys": keys(&report.refused_repo_keys),
        "unknown_keys": keys(&report.unknown_keys),
        "file_errors": report
            .file_errors
            .iter()
            .chain(&report.attribution_warnings)
            .map(|(file, e)| json!({"file": file, "error": e}))
            .collect::<Value>(),
        "invalid_rules": invalid_rules
            .iter()
            .map(|e| json!({"rule": e.rule, "reason": e.reason}))
            .collect::<Value>(),
    })
}

/// An Anthropic model by its bare id, as before models named their provider; any other as
/// `provider:model`.
fn model_name(model: &fusor_protocol::ModelRef) -> String {
    match model.provider {
        fusor_protocol::ProviderId::Anthropic => model.model.clone(),
        _ => model.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_run::tests::{Reads, project};
    use fusor_config::{PROJECT_SETTINGS_FILES, TrustStore};
    use std::fs;

    #[test]
    fn a_remembered_report_checks_and_loads_each_file_once() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let mut store = TrustStore::load(&paths.fusor_dir, &paths.home).unwrap();
        store.remember(root, &Default::default()).unwrap();
        fs::create_dir(root.join(".fusor")).unwrap();
        fs::write(root.join(".fusor/settings.json"), r#"{"model":"sonnet"}"#).unwrap();
        fs::write(
            root.join(".claude/settings.local.json"),
            r#"{"model":"fable","permissions":{"deny":["Write"]}}"#,
        )
        .unwrap();
        let reads = Reads::default();
        let (trust, settings, _) = report_settings(&paths, &reads, Some(&store));
        assert!(matches!(trust, Trust::Remembered(_)));
        assert_eq!(settings.model().as_deref(), Some("sonnet"));
        assert_eq!(settings.permissions().deny.len(), 1);
        for (_, name) in PROJECT_SETTINGS_FILES {
            assert_eq!(
                reads
                    .0
                    .borrow()
                    .iter()
                    .filter(|p| **p == root.join(name))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn a_report_with_new_rules_keeps_only_the_persons_settings_and_no_folder_view() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let mut store = TrustStore::load(&paths.fusor_dir, &paths.home).unwrap();
        store.remember(root, &Default::default()).unwrap();
        fs::write(paths.fusor_dir.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
        fs::write(
            root.join(".claude/settings.local.json"),
            r#"{"model":"sonnet","permissions":{"allow":["Write"]}}"#,
        )
        .unwrap();
        let (trust, settings, _) = report_settings(&paths, &fs, Some(&store));
        assert!(matches!(trust, Trust::NewRules));
        assert_eq!(settings.model().as_deref(), Some("opus"));
        assert!(settings.permissions().allow.is_empty());
    }
}
