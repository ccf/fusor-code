//! Report only settings consumed by launch. The merged JSON also contains inert
//! keys and arbitrary environment values, so walking that object would leak data.
use std::path::PathBuf;

use fusor_config::{MODEL_ALIASES, MergedSettings, Scope};
use fusor_policy::{PermissionMode, RuleError};
use fusor_protocol::Effort;
use fusor_supervisor::profile;
use serde::Serialize;
use serde_json::{Value, json};

use super::resolve::{Options, Resolution, Role};
use crate::headless::{self, ModelSource as Source};
use crate::{Launch, access, launch};

fn row(value: impl Serialize, origin: &Source) -> Value {
    let source = match origin {
        Source::Default => "built-in default".into(),
        Source::Flag(name) => (*name).to_owned(),
        Source::Session => "session".into(),
        Source::Unavailable => "delegation unavailable".into(),
        Source::File(Scope::Managed, _) => "managed policy".into(),
        Source::File(Scope::Flag, _) => "--settings".into(),
        Source::File(scope, path) => scope
            .folder_file()
            .map_or_else(|| path.display().to_string(), str::to_owned),
    };
    json!({"value":value, "source":source, "file":origin.file()})
}

fn from_file(source: Option<&(Scope, PathBuf)>) -> Source {
    source.map_or(Source::Default, |(scope, file)| {
        Source::File(*scope, file.clone())
    })
}

fn model(role: &Result<Role, String>) -> Value {
    match role {
        Ok(role) => {
            let mut entry = row(role.full(), &role.source);
            if let Some(reason) = role.unavailable
                && let Value::String(source) = &mut entry["source"]
            {
                source.push_str(&format!(" ({reason})"));
            }
            if let Some(explanation) = &role.automatic {
                entry["note"] = json!(explanation);
            }
            if let Some(check) = role.check {
                entry["check"] = json!(check);
            }
            if let Some(reason) = &role.error {
                entry["error"] = json!(reason);
            }
            entry
        }
        Err(reason) => json!({"value":null,"source":"unresolved","file":null,"error":reason}),
    }
}

/// Keep the configured URL path, without login information or query credentials.
fn endpoint(mut url: url::Url) -> String {
    let _ = url.set_password(None);
    let _ = url.set_username("");
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

pub(super) fn settings(
    launch: &Launch,
    s: &MergedSettings,
    flags: &Options,
    roles: &Resolution,
    invalid: &[RuleError],
) -> Value {
    let mut out = json!({
        "lead.model": model(&roles.lead),
        "sidekick.model": model(&roles.sidekick),
        "critic.model": model(&roles.critic),
    });
    critic_controls(&mut out, s, flags);
    model_settings(&mut out, s, flags, roles);
    out["maxBudgetUsd"] = budget(s, flags);
    permissions(&mut out, s, flags, invalid);
    preferences(&mut out, launch, s);
    providers(&mut out, s, flags, roles);
    // The proposal is merged through a trial personal file. Attribute only
    // rows actually supplied by that trial, never higher settings or flags.
    let personal = json!(launch.paths.fusor_dir.join("settings.json"));
    for (target, origin) in &roles.pending {
        let mut credit = |name: &str| {
            if let Some(entry) = out.get_mut(name)
                && entry["file"] == personal
            {
                entry["file"] = json!(origin.file);
                entry["source"] = json!(origin.label);
            }
        };
        credit(target);
        if target == "effortLevel" {
            credit("lead.effort");
        }
    }
    out
}

/// A report may discover a repository only after the trust and model checks.
pub(super) fn delegation(out: &mut Value, launch: &Launch, flags: &Options, roles: &Resolution) {
    let unavailable = |role: &Result<Role, String>| match role {
        Err(error) => Some(error.clone()),
        Ok(role) => role
            .unavailable
            .map(str::to_owned)
            .or_else(|| role.error.clone()),
    };
    let reason = if flags.no_delegate {
        Some("--no-delegate".into())
    } else if roles.settings.sandbox().enabled || roles.settings.sandbox().invalid {
        Some("the sandbox is unavailable in this build".into())
    } else {
        unavailable(&roles.sidekick)
            .or_else(|| unavailable(&roles.lead))
            .or_else(|| {
                roles
                    .sidekick
                    .as_ref()
                    .is_ok_and(|s| s.model.is_none())
                    .then(|| "sidekick.model is none".into())
            })
    };
    let status = |reason: Option<&str>, note: &str, source: &str| {
        let (value, note) = reason.map_or(("available", note), |why| ("unavailable", why));
        json!({"value":value, "note":note, "source":source, "file":null})
    };
    out["delegation.scouting"] = status(
        reason.as_deref(),
        "live, read-only",
        "folder trust and models",
    );
    let source = "folder, models and Git";
    let (copy, pending) = match reason {
        Some(why) => (Some(why), ""),
        None => match launch::private_repo(&launch.paths) {
            Err(why) => (Some(why.to_owned()), ""),
            Ok(repo) if repo.is_private() => (
                None,
                "private history outside the folder, free space and snapshot checks pending",
            ),
            Ok(_) => (None, "private copy, free space and snapshot checks pending"),
        },
    };
    out["delegation.privateQuery"] = status(copy.as_deref(), pending, source);
    let plan = out["permissions.defaultMode"]["value"] == PermissionMode::Plan.name();
    let edits = copy
        .as_deref()
        .or(plan.then_some("plan mode disallows edits"));
    out["delegation.edits"] = status(edits, pending, source);
    out["delegation.landing"] = status(
        edits,
        "Chat lands accepted, unflagged merges automatically when the tree is safe to update. \
         Protected changes, overridden checks and conflicts can be held. \
         -p holds unless --land in-place is set and the final checks allow landing.",
        source,
    );
}

fn source(s: &MergedSettings, pointer: &str, flag: &'static str, set: bool) -> Source {
    let origin = from_file(s.sources.get(pointer));
    if set && !matches!(origin, Source::File(Scope::Managed, _)) {
        Source::Flag(flag)
    } else {
        origin
    }
}

fn model_settings(out: &mut Value, s: &MergedSettings, flags: &Options, roles: &Resolution) {
    let file = |pointer: &str| from_file(s.sources.get(pointer));
    let lead = roles.lead.as_ref().ok().and_then(|r| r.model.as_ref());
    let sidekick = roles.sidekick.as_ref().ok().and_then(|r| r.model.as_ref());
    for (key, role) in [("lead.cacheTtl", lead), ("sidekick.cacheTtl", sidekick)] {
        if let Some(role) = role {
            let model = &role.model;
            let family = fusor_provider::cache::family(model.provider, &model.model);
            let tier = family.resolve(headless::cache_intent(s, model, false));
            out[key] = row(
                tier,
                &file(&format!("/providers/{}/cacheTtl", model.provider)),
            );
            if key == "lead.cacheTtl" {
                let solo = family.resolve(headless::cache_intent(s, model, true));
                if solo != tier {
                    out[key]["note"] = json!(format!(
                        "Chat uses {}. A solo -p run uses the short tier ({}).",
                        tier.as_str(),
                        solo.as_str()
                    ));
                }
            }
        }
    }
    let (profile, level) = match lead {
        Some(lead) => headless::run_profile(
            flags.level,
            s,
            &lead.model,
            sidekick.map(|m| &m.model),
            &roles.available,
        ),
        None => (
            profile::generic(),
            headless::with_flag(
                s.level_choice(),
                flags.level.map(profile::LevelName::as_str),
            )
            .and_then(|name| name.parse().ok())
            .unwrap_or_default(),
        ),
    };
    out["profile.level"] = row(
        level.as_str(),
        &source(s, "/profile/level", "--level", flags.level.is_some()),
    );
    let defaults = profile.level(level);
    let request = s.lead_effort();
    let effort_source = source(
        s,
        request.map_or("/effortLevel", |v| v.pointer),
        "--effort",
        flags.effort.is_some(),
    );
    let effort = headless::with_flag(request, flags.effort.map(Effort::from));
    out["lead.effort"] = row(effort.unwrap_or(defaults.lead_effort), &effort_source);
    let pair = s.sidekick_effort().map(|v| v.value);
    out["sidekick.effort"] = row(
        pair.unwrap_or(defaults.sidekick_effort),
        &file("/pairEffort"),
    );
    out["pairEffort"] = row(pair, &file("/pairEffort"));
    out["effortLevel"] = if matches!(effort_source, Source::Flag(_))
        || request.is_some_and(|r| r.pointer == "/effortLevel")
    {
        row(effort, &effort_source)
    } else {
        row(Value::Null, &Source::Default)
    };
}

fn critic_controls(out: &mut Value, s: &MergedSettings, flags: &Options) {
    let controls = flags.critic.controls(s);
    let depth = match controls.depth {
        headless::CriticDepth::Context => "context",
        headless::CriticDepth::Diff => "diff",
    };
    let values = [
        json!(depth),
        json!(controls.timeout.as_secs()),
        json!(controls.context_percent),
        json!(controls.rounds),
        json!(controls.reply.max_findings),
        json!(controls.reply.max_problem_chars),
    ];
    for ((pointer, flag, set), value) in flags.critic.control_flags().into_iter().zip(values) {
        out[pointer[1..].replace('/', ".")] = row(value, &source(s, pointer, flag, set));
    }
}

fn budget(s: &MergedSettings, flags: &Options) -> Value {
    let budget_source = source(
        s,
        "/maxBudgetUsd",
        "--max-budget-usd",
        flags.max_budget_usd.is_some(),
    );
    let budget = if matches!(budget_source, Source::Flag(_)) {
        Ok(flags.max_budget_usd)
    } else {
        s.value
            .get("maxBudgetUsd")
            .map(crate::carry::budget)
            .transpose()
    };
    match budget {
        Ok(value) => row(
            value.map(|d| {
                d.to_string()
                    .parse::<Value>()
                    .unwrap_or_else(|_| json!(d.to_string()))
            }),
            &budget_source,
        ),
        Err(e) => {
            let mut entry = row(Value::Null, &budget_source);
            entry["error"] = json!(e);
            entry
        }
    }
}

fn permissions(out: &mut Value, s: &MergedSettings, flags: &Options, invalid: &[RuleError]) {
    let (mode, refused) = launch::settings_mode(s);
    let (mode, origin) = if let Some(mode) = flags.permission_mode {
        (mode, Source::Flag("--permission-mode"))
    } else if let Some(mode) = mode.as_deref().and_then(PermissionMode::parse) {
        let origin = if refused.is_some() {
            from_file(s.own_default_mode_source())
        } else {
            from_file(s.sources.get("/permissions/defaultMode"))
        };
        (mode, origin)
    } else {
        (PermissionMode::Default, Source::Default)
    };
    out["permissions.defaultMode"] = row(mode.name(), &origin);
    for name in ["deny", "ask", "allow"] {
        out[format!("permissions.{name}")] = s
            .permission_rules(name)
            .filter(|r| !invalid.iter().any(|e| e.rule == r.value))
            .map(|r| row(r.value, &Source::File(r.scope, r.file.into())))
            .collect();
    }
}

fn preferences(out: &mut Value, launch: &Launch, s: &MergedSettings) {
    let file = |pointer: &str| from_file(s.sources.get(pointer));
    let sandbox = s.sandbox();
    let attribution = s.attribution();
    for (pointer, value) in [
        ("/attribution/commit", json!(attribution.commit)),
        ("/attribution/pr", json!(attribution.pr)),
        (
            "/sidekick/keepRemoteCredentials",
            json!(s.keep_remote_credentials()),
        ),
        (
            "/providers/maxWaitMinutes",
            json!(s.max_wait().as_secs() / 60),
        ),
        ("/providers/openrouter/zdr", json!(s.openrouter_zdr())),
        ("/output/capChars", json!(s.cap_chars())),
        (
            "/extensions/skillShell",
            json!(
                s.value
                    .pointer("/extensions/skillShell")
                    .is_none_or(|v| v == true)
            ),
        ),
        (
            "/disableSkillShellExecution",
            json!(
                s.value
                    .get("disableSkillShellExecution")
                    .is_some_and(|v| v != false)
            ),
        ),
        ("/sandbox/enabled", json!(sandbox.enabled)),
        (
            "/sandbox/network/allowedHosts",
            json!(sandbox.allowed_hosts),
        ),
        ("/sandbox/readPaths", json!(sandbox.read_paths)),
        ("/sandbox/env", json!(sandbox.env)),
        (
            "/autoCompactBackgroundEnabled",
            json!(s.auto_compact_background_enabled()),
        ),
        ("/autoCompactWindow", json!(s.auto_compact_window())),
        ("/autoCompactEnabled", json!(s.auto_compact_enabled())),
        (
            "/launchBanner",
            json!(
                s.value
                    .get("launchBanner")
                    .and_then(Value::as_str)
                    .unwrap_or("animated")
            ),
        ),
        ("/updateCheck", json!(s.update_check())),
    ] {
        let origin = match pointer {
            "/autoCompactWindow" if value.is_null() => Source::Default,
            "/autoCompactEnabled" if !s.value["autoCompactEnabled"].is_boolean() => Source::Default,
            _ => file(pointer),
        };
        out[pointer[1..].replace('/', ".")] = row(value, &origin);
    }
    if launch
        .env
        .get("FUSOR_NO_UPDATE_CHECK")
        .is_some_and(|s| !s.is_empty())
    {
        out["updateCheck"] = row(false, &Source::Flag("FUSOR_NO_UPDATE_CHECK"));
    }
    for (alias, variable) in MODEL_ALIASES {
        let key = format!("modelAliases.{alias}");
        let origin = file(&format!("/modelAliases/{alias}"));
        out[key] = if let Some(id) = s.user_env(variable) {
            row(id, &origin)
        } else if let Some(id) = launch.env.get(variable).filter(|s| !s.is_empty()) {
            row(id, &Source::Flag(variable))
        } else {
            let default = fusor_provider::catalogue::MODELS
                .iter()
                .find(|model| model.override_var == Some(variable))
                .map(|model| model.direct.1);
            row(default, &Source::Default)
        };
    }
}

fn providers(out: &mut Value, s: &MergedSettings, flags: &Options, roles: &Resolution) {
    let file = |pointer: &str| from_file(s.sources.get(pointer));
    for (provider, default) in [
        ("anthropic", headless::DEFAULT_BASE_URL),
        ("openai", headless::DEFAULT_OPENAI_BASE_URL),
        ("openrouter", headless::DEFAULT_OPENROUTER_BASE_URL),
    ] {
        let url = s.base_url(provider).map(endpoint);
        out[format!("providers.{provider}.baseUrl")] = row(
            url.as_deref().unwrap_or(default),
            &file(&format!("/providers/{provider}/baseUrl")),
        );
        let ttl = format!("/providers/{provider}/cacheTtl");
        out[format!("providers.{provider}.cacheTtl")] = row(s.value.pointer(&ttl), &file(&ttl));
    }
    let origin = source(
        s,
        "/providers/openai/auth",
        "--openai-auth",
        flags.openai_auth.is_some(),
    );
    out["providers.openai.auth"] = match &roles.auth {
        Ok(Some(access::Access::ChatGpt)) => row("chatgpt", &origin),
        Ok(Some(access::Access::ApiKey)) => row("apiKey", &origin),
        Ok(None) => row("auto", &origin),
        Err(e) => {
            let mut entry = row(Value::Null, &origin);
            entry["error"] = json!(e);
            entry
        }
    };
}

/// Use the same redacted rows in the two formats.
pub(super) fn print(doc: &Value) {
    use super::safe;
    let display = |value: &Value| match value {
        Value::String(s) if s.is_empty() => "\"\"".into(),
        Value::String(s) => safe(s),
        Value::Null => "unset".into(),
        _ => safe(value),
    };
    let describe = |entry: &Value| {
        let mut source = display(&entry["source"]);
        if matches!(source.as_str(), "managed policy" | "--settings") {
            source.push(' ');
            source.push_str(&display(&entry["file"]));
        }
        let mut text = format!("{:<28}  {source}", display(&entry["value"]));
        for key in ["error", "check", "note"] {
            if let Some(note) = entry[key].as_str() {
                text.push_str(&format!(" ({})", safe(&note)));
            }
        }
        text
    };
    println!("\nEffective settings");
    println!("  {:<34} {:<28}  Source", "Setting", "Value");
    for (name, entry) in doc["effective"].as_object().expect("an object") {
        if let Some(rules) = entry.as_array() {
            if rules.is_empty() {
                println!("  {name:<34} {:<28}  built-in default", "[]");
            }
            for rule in rules {
                println!("  {name:<34} {}", describe(rule));
            }
        } else {
            println!("  {name:<34} {}", describe(entry));
        }
    }
    for skip in doc["skipped_models"].as_array().expect("a list") {
        let action = if skip["using"].is_null() {
            "No usable fallback.".into()
        } else {
            format!(
                "Using {} from {}.",
                display(&skip["using"]["value"]),
                display(&skip["using"]["source"])
            )
        };
        println!(
            "Skipped {} choice {}. {} {action}",
            display(&skip["role"]),
            display(&skip["value"]),
            display(&skip["reason"])
        );
    }
    if let Some(unused) = doc["unused_claude_keys"]
        .as_array()
        .filter(|v| !v.is_empty())
    {
        println!("\nClaude keys present but not used");
        for group in unused {
            let names = group["keys"]
                .as_array()
                .expect("a list")
                .iter()
                .map(display)
                .collect::<Vec<_>>();
            println!("  {}    {}", display(&group["file"]), names.join(", "));
        }
    }
    println!();
}
