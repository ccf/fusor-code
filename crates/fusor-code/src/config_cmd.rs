//! Explain a fresh launch without importing settings, writing trust or opening a provider.

mod effective;
mod resolve;
mod roles;
mod skills;
pub(crate) use resolve::{Options, Purpose, Resolution};

use std::fmt::Write as _;
use std::path::Path;

use fusor_config::{
    ConfigPaths, KeyRef, MergedSettings, ParseReport, ReadFs, TrustState, TrustStore, TrustView,
    load_launch_instructions, load_settings,
};
use fusor_policy::{PermissionMode, Policy, RuleError};
use serde_json::{Value, json};

use crate::launch::{folder_cost_settings, folder_loosened_mode, settings_mode};
use crate::{Launch, exit, first_run, headless};

pub(crate) enum Trust {
    Listed(TrustView),
    Remembered(TrustView),
    NewRules,
    None,
}

/// Check the stored rules against the very bytes merged into the report. Never
/// narrow a record here. A failed check also withholds the instruction view.
pub(crate) fn report_settings(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    store: Option<&TrustStore>,
    flag_file: &mut Option<std::path::PathBuf>,
) -> (Trust, MergedSettings, ParseReport) {
    let root = &paths.project_root;
    let mut trust = Trust::None;
    if let Some(store) = store {
        let lookup = store.lookup(root);
        let accepted = lookup
            .rules()
            .map(|rules| first_run::Accepted::new(rules.clone(), false));
        if lookup.is_tree() || accepted.is_some() {
            match first_run::load_checked(
                paths,
                fs,
                TrustState::Trusted,
                flag_file.as_deref(),
                accepted.as_ref(),
            ) {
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
    // An explicit path (including a symlink) can also point into the checkout.
    // Do not give that file the higher --settings precedence before trust.
    let blocked = flag_file
        .as_ref()
        .map(|p| paths.cwd.join(p))
        .filter(|p| fs.canonicalize(p).is_ok_and(|path| path.starts_with(root)));
    if blocked.is_some() {
        // The import trial re-merges the settings. It must skip this file too.
        *flag_file = None;
    }
    let (settings, mut report) =
        load_settings(paths, fs, TrustState::Untrusted, flag_file.as_deref());
    if let Some(file) = blocked {
        report.file_errors.push((
            file,
            "--settings is inside this untrusted folder. Review it and run `fusor trust` first."
                .into(),
        ));
    }
    (trust, settings, report)
}

pub fn run(mut flags: Options) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let root = &paths.project_root;
    let store = first_run::load_store(paths);
    // A report can still explain what it could read when the settings
    // directory cannot be opened or locked. It never writes this snapshot.
    let (snapshot, lock_error) = crate::carry::snapshot_fs(&launch)
        .unwrap_or_else(|e| (crate::carry::read_snapshot(&launch), Some(e)));
    let (how, settings, mut report) =
        report_settings(paths, &snapshot, store.as_ref().ok(), &mut flags.settings);
    if let Some(error) = lock_error {
        report.file_errors.push((
            paths.fusor_dir.clone(),
            format!("Could not lock the settings directory. Read without the lock. {error}"),
        ));
    }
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
    let (keys, scanner) = crate::launch::keys_and_scanner(&launch);
    let trust = if view.is_some() {
        TrustState::Trusted
    } else {
        TrustState::Untrusted
    };
    let choices = Resolution::new(
        &launch,
        &snapshot,
        settings,
        &flags,
        &keys,
        &scanner,
        Purpose::Report(trust),
    );
    let settings = &choices.settings;
    let (mode, refused_mode) = settings_mode(settings);
    if let Some(file) = refused_mode {
        report.refused_repo_keys.push(KeyRef {
            file: root.join(file),
            pointer: "/permissions/defaultMode".into(),
        });
    }
    let folder_mode = folder_loosened_mode(settings).filter(|_| flags.permission_mode.is_none());
    let mut policy = Policy::from_settings(
        &settings.permissions(),
        flags
            .permission_mode
            .unwrap_or_else(|| PermissionMode::from_setting(mode.as_deref())),
        false,
        root,
        &paths.home,
        &paths.fusor_dir,
    );
    let mut folder_cost = folder_cost_settings(
        settings,
        flags.effort.is_some(),
        flags.level.is_some(),
        choices.sidekick.as_ref().is_ok_and(|r| r.model.is_some()),
    );
    let mut effective =
        effective::settings(&launch, settings, &flags, &choices, &policy.invalid_rules);
    effective::delegation(&mut effective, &launch, &flags, &choices);
    let skipped_models = skipped_models(settings, &choices, &effective, &mut report);
    let lead_role = choices.lead.as_ref().ok();
    let lead = lead_role.and_then(|r| r.model.as_ref());
    let model_check = lead_role.and_then(|r| r.check);
    let model_error = choices.lead.as_ref().err();
    let source = lead_role
        .map(|r| &r.source)
        .unwrap_or(&headless::ModelSource::Default);
    if let Some(file) = source.folder()
        && let Some(setting) = settings
            .model_choices(fusor_protocol::AgentRole::Lead)
            .nth(choices.skipped.lead.len())
    {
        let key = if setting.pointer == "/model" {
            "model"
        } else {
            "lead.model"
        };
        folder_cost.insert(0, (key, setting.value.into(), file));
    }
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

    // RuleError's Display implementation quotes the rule using debug escapes.
    // Match secrets before that transform, including those with quotes or tabs.
    for problem in &mut policy.invalid_rules {
        problem.rule = scanner.redact(&problem.rule).text;
    }
    let mut doc = report_json(&report, &policy.invalid_rules);
    skills::report(&mut doc, &launch, settings, trust, &policy);
    if let Some(error) = &choices.import_error {
        doc["import_error"] = json!(error);
    }
    doc["import_warnings"] = json!(choices.import_diagnostics.warnings);
    doc["import_notices"] = json!(choices.import_diagnostics.notices);
    doc["effective"] = effective;
    doc["skipped_models"] = skipped_models;
    doc["unused_claude_keys"] = settings
        .unused_claude_keys
        .iter()
        .map(|(file, keys)| json!({"file":file, "keys":keys}))
        .collect();
    if flags.json {
        doc["project_root"] = json!(root);
        doc["trusted"] = json!(view.is_some());
        doc["trust"] = json!(key);
        doc["model"] = json!(lead.as_ref().map(|l| model_name(&l.model)));
        doc["model_1m"] = json!(lead.as_ref().is_some_and(|l| l.one_m));
        doc["model_error"] = json!(model_error);
        for (name, value, _) in attribution_fields {
            doc["attribution"][name] = json!({
                "value": value, "file": doc["effective"][format!("attribution.{name}")]["file"]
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
        redact(&mut doc, &scanner);
        println!("{}", printed_json(&doc));
    } else {
        redact(&mut doc, &scanner);
        let safe = |v: &dyn std::fmt::Display| safe(&scanner.redact(&v.to_string()).text);
        println!("Project root: {}", safe(&root.display()));
        println!("Trusted: {line}");
        if let Some(e) = trust_error {
            println!("Trust store: {}", safe(&e));
        }
        for line in choices.import_lines() {
            println!("Settings import: {}", safe(line));
        }
        if let Some(error) = &choices.import_error {
            println!("Cannot preview a pending settings import. {}", safe(error));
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
                _ if choices.pending.contains_key(&format!("attribution.{name}")) => {
                    safe(&choices.pending[&format!("attribution.{name}")].label)
                }
                None => "built-in default".into(),
                Some((scope, file)) => scope.folder_file().map_or_else(
                    || safe(&file.display()),
                    |rel| format!("{rel} in this folder"),
                ),
            };
            let shown = if value.is_empty() {
                "off".into()
            } else {
                safe(&json!(scanner.redact(value).text))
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
        effective::print(&doc);
        skills::print(&doc);
        roles::print(&doc);
        let text = scanner
            .redact(&report_text(&report, &policy.invalid_rules))
            .text;
        if text.is_empty()
            && ["skill_diagnostics", "role_diagnostics"]
                .iter()
                .all(|key| doc[key].as_array().is_none_or(Vec::is_empty))
            && choices.skipped.reasons().next().is_none()
            && choices.skipped_critic.is_empty()
            && choices.import_error.is_none()
            && choices.import_diagnostics.lines().next().is_none()
        {
            println!("Nothing was skipped.");
        } else {
            print!("{text}");
        }
    }
    exit::OK
}

/// Only repository models can fall through. Each rejection corresponds
/// to the next candidate for that role, in launch order.
fn skipped_models(
    settings: &MergedSettings,
    choices: &Resolution,
    effective: &Value,
    report: &mut ParseReport,
) -> Value {
    use fusor_protocol::AgentRole;
    let mut skipped_models = Vec::new();
    let lead = settings.model_choices(AgentRole::Lead);
    let sidekick = settings.model_choices(AgentRole::Sidekick);
    for (role, key, names, reasons) in [
        (
            "lead",
            "lead.model",
            lead.collect::<Vec<_>>(),
            &choices.skipped.lead,
        ),
        (
            "sidekick",
            "sidekick.model",
            sidekick.collect(),
            &choices.skipped.sidekick,
        ),
        (
            "critic",
            "critic.model",
            settings.critic_choices().collect(),
            &choices.skipped_critic,
        ),
    ] {
        for (setting, reason) in names.into_iter().zip(reasons) {
            // Older reports only checked the lead. Keep that contract and
            // explain the other fallbacks in skipped_models alone.
            if role == "lead" {
                report.refused_repo_keys.push(KeyRef {
                    file: setting.file.into(),
                    pointer: setting.pointer.into(),
                });
            }
            // Never reproduce a terminal escape sequence embedded in a rejected ID.
            let (value, reason) = if setting.value.chars().any(char::is_control) {
                (
                    "[invalid model name]",
                    "Skipped a model name containing control characters.",
                )
            } else {
                (setting.value, reason.as_str())
            };
            let using = effective[key]
                .get("error")
                .is_none()
                .then_some(&effective[key]);
            skipped_models.push(json!({
                "role":role, "file":setting.file, "value":value, "reason":reason, "using":using
            }));
        }
    }
    Value::Array(skipped_models)
}

/// Redact complete strings before JSON escaping. Keys in the report schema are
/// constants. File paths, arbitrary setting names and rule text are all values.
fn redact(doc: &mut Value, scanner: &fusor_secrets::Scanner) {
    match doc {
        Value::Object(obj) => obj.values_mut().for_each(|v| redact(v, scanner)),
        Value::Array(items) => items.iter_mut().for_each(|v| redact(v, scanner)),
        Value::String(s) => *s = scanner.redact(s).text,
        _ => {}
    }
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
        let (trust, settings, _) = report_settings(&paths, &reads, Some(&store), &mut None);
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
        let (trust, settings, _) = report_settings(&paths, &fs, Some(&store), &mut None);
        assert!(matches!(trust, Trust::NewRules));
        assert_eq!(settings.model().as_deref(), Some("opus"));
        assert!(settings.permissions().allow.is_empty());
    }
}
