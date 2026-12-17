//! `fusor config report`: what loading this directory's config skipped, refused or does
//! not support yet. In M0 this is how unsupported config is reported.

use std::fmt::Write as _;
use std::path::Path;

use fusor_config::{KeyRef, ParseReport, TrustState, load_launch_instructions, load_settings};
use fusor_policy::{PermissionMode, Policy, RuleError};
use serde_json::{Value, json};

use crate::launch::{folder_cost_settings, folder_loosened_mode, settings_mode};
use crate::{Launch, exit, headless, stats, trust_cmd};

pub fn run(as_json: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let root = &paths.project_root;
    let (view, trust_error) = match trust_cmd::persisted(paths) {
        Ok(v) => (Some(v), None),
        Err(e) => (None, Some(e)),
    };
    let trust = |dir: &Path| {
        view.as_ref()
            .map_or(TrustState::Untrusted, |v| v.state_for(dir))
    };
    let state = trust(root);
    let (settings, mut report) = load_settings(paths, &launch.fs, state, None);
    let (_, instructions) = load_launch_instructions(paths, &launch.fs, &trust);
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
    let trusted = state == TrustState::Trusted;
    // A run with this config would stop on a bad override variable; the report says why.
    let keys = headless::provider_keys(&launch.env, &headless::stored_keys(&paths.fusor_dir));
    // As at launch, a folder's `model` leads only when it has a price.
    let prices = stats::prices(&paths.fusor_dir);
    let chosen = headless::choose_models(
        None,
        None,
        false,
        &settings,
        &launch.env,
        &keys.available(),
        &|m| headless::has_price(&prices, m),
    );
    let folder_model = chosen.as_ref().ok().and_then(|m| m.folder_model);
    let folder_cost = folder_cost_settings(&settings, false, false, folder_model);
    let (lead, model_error, refused_model) = match chosen {
        Ok(models) => (Some(models.lead), None, models.refused_model),
        Err(e) => (
            None,
            Some(e.to_string()),
            // No lead to compare with.
            headless::unused_folder_model(None, &settings),
        ),
    };
    if let Some(file) = refused_model {
        report.refused_repo_keys.push(KeyRef {
            file: root.join(file),
            pointer: "/model".into(),
        });
    }
    // An unsupported model mode is listed with the unsupported keys, at the `model` key.
    let unsupported_model = lead
        .as_ref()
        .and_then(|l| l.unsupported.as_ref())
        .map(|note| {
            let source = if refused_model.is_some() {
                settings.own_model_source()
            } else {
                settings.model_source()
            };
            (
                source.map(Path::to_path_buf).unwrap_or_default(),
                note.clone(),
            )
        });

    if as_json {
        let mut doc = report_json(&report, &policy.invalid_rules);
        doc["project_root"] = json!(root);
        doc["trusted"] = json!(trusted);
        doc["model"] = json!(lead.as_ref().map(|l| model_name(&l.model)));
        doc["model_1m"] = json!(lead.as_ref().is_some_and(|l| l.one_m));
        doc["model_error"] = json!(model_error);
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
        if trusted {
            println!("Trusted: yes");
        } else {
            println!("Trusted: no, so no repo config was read");
        }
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
                println!("Model: {}{one_m}", safe(&model_name(&lead.model)));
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
        "Refused in repo files (a folder cannot set endpoints, keys or commands, choose where \
         code is sent, or loosen your permission mode)",
        &report.refused_repo_keys,
    );
    keys(&mut out, "Unknown keys (ignored)", &report.unknown_keys);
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
