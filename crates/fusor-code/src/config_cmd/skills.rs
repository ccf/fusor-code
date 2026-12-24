//! The same local catalog and read checks as a fresh launch. Only header
//! information enters the report. Keep all user-defined names in JSON values
//! so the common redaction pass runs before either output format is rendered.

use std::sync::Arc;

use fusor_config::{MergedSettings, TrustState};
use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::{Policy, PolicyOverlay};
use fusor_tools::IgnoreMatcher;
use serde_json::{Value, json};

use super::roles;
use crate::{Launch, launch};

pub(super) fn report(
    doc: &mut Value,
    launch: &Launch,
    settings: &MergedSettings,
    trust: TrustState,
    policy: &Policy,
) {
    let paths = &launch.paths;
    let switches = |kind: &str, enabled: &dyn Fn(&str) -> bool| -> Value {
        let entries = settings.value.get(kind).and_then(Value::as_object);
        let names = entries.into_iter().flat_map(|map| map.keys());
        let source = paths.fusor_dir.join("settings.json");
        names
            .map(|name| json!({"name":name, "enabled":enabled(name), "source":source}))
            .collect()
    };
    doc["skill_switches"] = switches("skills", &|name| settings.skill_enabled(name));
    doc["role_switches"] = switches("agents", &|name| settings.role_enabled(name));
    let overlay = Arc::new(PolicyOverlay::new());
    if trust == TrustState::Trusted {
        let ignored = match SessionIgnore::load(
            &paths.project_root,
            &paths.fusor_dir,
            Some(&paths.tasks_dir),
            None,
        ) {
            Ok(ignored) => ignored,
            Err(e) => {
                let why = json!([{"source":e.path.to_string_lossy(),"reason":e.reason}]);
                doc["skills"] = json!([]);
                doc["skill_diagnostics"] = why.clone();
                doc["roles"] = json!([]);
                doc["role_diagnostics"] = why;
                return;
            }
        };
        overlay.set_ignored(Some(Arc::new(IgnoreMatcher::new(Arc::new(ignored)))));
    }

    let found = launch::discover_roles(launch, settings, trust, policy, overlay.clone());
    roles::report(doc, &found);
    let catalog = launch::discover_skills(launch, settings, trust, policy, overlay);
    doc["skills"] = catalog.all().map(|s| json!({
        "kind":s.kind.name(), "name":s.name, "description":s.description, "source":s.source.to_string_lossy(),
        "version":s.version, "model_invocable":s.model_invocable, "user_invocable":s.user_invocable,
        "license":s.license, "compatibility":s.compatibility, "metadata":s.metadata,
    })).collect();
    doc["skill_diagnostics"] = catalog
        .diagnostics()
        .iter()
        .map(|(source, reason)| (source.as_path(), reason.clone()))
        .chain(catalog.all().filter_map(|s| {
            let ignored = fusor_agent::ignored_tools(s, &paths.project_root)?;
            Some((s.source.as_path(), ignored))
        }))
        .map(|(source, reason)| json!({"source":source.to_string_lossy(),"reason":reason}))
        .collect();
}

/// Print only values from the redacted report.
pub(super) fn print(doc: &Value) {
    let rows = |key: &str| doc[key].as_array().into_iter().flatten();
    let shown = |v: &Value| fusor_agent::tag_escaped(&super::safe(&v.as_str().unwrap_or_default()));
    for row in rows("skill_switches") {
        println!(
            "skills.{}.enabled  {}  {}",
            shown(&row["name"]),
            row["enabled"],
            shown(&row["source"])
        );
    }
    for row in rows("skills") {
        let visibility = if row["model_invocable"] == false {
            " (user only)"
        } else if row["user_invocable"] == false {
            " (lead only)"
        } else {
            ""
        };
        println!(
            "{} {}{visibility}  {}  {}",
            if row["kind"] == "command" {
                "Command"
            } else {
                "Skill"
            },
            shown(&row["name"]),
            shown(&row["description"]),
            shown(&row["source"])
        );
        for key in ["version", "license", "compatibility", "metadata"] {
            if row[key].is_string() {
                println!("  {key}  {}", shown(&row[key]));
            }
        }
    }
    for row in rows("skill_diagnostics") {
        let source = row["source"].as_str().unwrap_or_default();
        let command = source.contains("/commands") && !source.ends_with("/SKILL.md");
        let kind = if command { "Command" } else { "Skill" };
        println!(
            "{kind} {}  {}",
            shown(&row["source"]),
            shown(&row["reason"])
        );
    }
}
