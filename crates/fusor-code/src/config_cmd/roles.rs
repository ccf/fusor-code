//! The roles that subagent files give, from the same read checks as skills. As there, every
//! name a file chose is a JSON value, so the common redaction covers it.

use fusor_config::roles::RoleCatalog;
use serde_json::{Value, json};

const DOCUMENTATION: &str = "no name in its header, taken as documentation";

pub(super) fn report(doc: &mut Value, catalog: &RoleCatalog) {
    doc["roles"] = catalog
        .all()
        .map(|r| {
            json!({
                "name":r.name, "description":r.description, "source":r.source.to_string_lossy(),
                "version":r.version, "tools":r.limits.tools, "disallowed_tools":r.limits.disallowed,
                "permission_mode":r.mode, "model":r.model, "effort":r.effort,
                "max_turns":r.max_turns, "skills":r.skills,
                "isolation":r.worktree.then_some("worktree"),
            })
        })
        .collect();
    let skipped = catalog.diagnostics().iter().cloned();
    let ignored = catalog.all().filter(|r| !r.ignored_tools.is_empty());
    let ignored = ignored.map(|r| {
        let entries = r.ignored_tools.join(", ");
        let why = format!("ignored in the tool lists: {entries}");
        (r.source.clone(), why)
    });
    let files = catalog.documentation().iter();
    let files = files.map(|file| (file.clone(), DOCUMENTATION.to_owned()));
    doc["role_diagnostics"] = skipped
        .chain(ignored)
        .chain(files)
        .map(|(source, reason)| json!({"source":source.to_string_lossy(), "reason":reason}))
        .collect();
}

/// Print only values from the redacted report.
pub(super) fn print(doc: &Value) {
    let rows = |key: &str| doc[key].as_array().into_iter().flatten();
    let shown = |v: &Value| {
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Array(items) => {
                let items: Vec<_> = items.iter().filter_map(Value::as_str).collect();
                items.join(", ")
            }
            other => other.to_string(),
        };
        fusor_agent::tag_escaped(&super::safe(&text))
    };
    for row in rows("role_switches") {
        println!(
            "agents.{}.enabled  {}  {}",
            shown(&row["name"]),
            row["enabled"],
            shown(&row["source"])
        );
    }
    for row in rows("roles") {
        println!(
            "Role {}  {}  {}",
            shown(&row["name"]),
            shown(&row["description"]),
            shown(&row["source"])
        );
        for key in [
            "version",
            "tools",
            "disallowed_tools",
            "permission_mode",
            "model",
            "effort",
            "max_turns",
            "skills",
            "isolation",
        ] {
            let value = &row[key];
            if !value.is_null() && value.as_array().is_none_or(|items| !items.is_empty()) {
                println!("  {key}  {}", shown(value));
            }
        }
    }
    for row in rows("role_diagnostics") {
        println!("Role {}  {}", shown(&row["source"]), shown(&row["reason"]));
    }
}
