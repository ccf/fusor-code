//! Use the same read checks for headers in a launch and in an offline report.

use super::*;
use fusor_config::roles::RoleCatalog;
use fusor_config::skills::{HeaderCheck, Kind, SkillCatalog};
use fusor_policy::{Policy, ToolCall, evaluate};
use fusor_protocol::Decision;

pub(crate) fn discover_skills(
    launch: &Process,
    settings: &MergedSettings,
    trust: TrustState,
    policy: &Policy,
    overlay: Arc<PolicyOverlay>,
) -> SkillCatalog {
    let can_read = header_check(launch, policy, overlay);
    SkillCatalog::new(&launch.paths, &launch.fs, trust, settings, can_read)
}

pub(crate) fn discover_roles(
    launch: &Process,
    settings: &MergedSettings,
    trust: TrustState,
    policy: &Policy,
    overlay: Arc<PolicyOverlay>,
) -> RoleCatalog {
    let can_read = header_check(launch, policy, overlay);
    RoleCatalog::new(&launch.paths, &launch.fs, trust, settings, can_read)
}

/// Whether the lead could read a file without a question.
fn header_check(launch: &Process, policy: &Policy, overlay: Arc<PolicyOverlay>) -> HeaderCheck {
    let base = policy.clone();
    let cwd = launch.paths.cwd.clone();
    Arc::new(move |path| {
        let Some(file_path) = path.to_str() else {
            return false;
        };
        let call = ToolCall {
            tool: "Read",
            input: &serde_json::json!({"file_path":file_path}),
            cwd: &cwd,
        };
        evaluate(&overlay.apply(&base, None), &call) == Decision::Allow
    })
}

pub(super) fn enabled(catalog: &SkillCatalog) -> ((usize, usize), bool) {
    let entries = catalog.listing();
    let count = |kind| {
        entries
            .iter()
            .filter(|s| s.kind == kind && s.state == fusor_config::skills::State::On)
            .count()
    };
    let skipped = entries
        .iter()
        .any(|e| matches!(e.state, fusor_config::skills::State::Skipped(_)));
    ((count(Kind::Skill), count(Kind::Command)), skipped)
}

pub(super) fn found(catalog: &SkillCatalog, lines: &mut String) {
    let count = |kind| catalog.all().filter(|s| s.kind == kind).count();
    let (skills, commands) = (count(Kind::Skill), count(Kind::Command));
    if skills + commands > 0 || !catalog.diagnostics().is_empty() {
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        lines.push_str(&format!("\nFound {skills} skill{}", plural(skills)));
        if commands > 0 {
            lines.push_str(&format!(" and {commands} command{}", plural(commands)));
        }
        lines.push('.');
    }
}

pub(super) fn warnings(
    catalog: &SkillCatalog,
    policy: &Policy,
    scanner: &Scanner,
    lines: &mut String,
) {
    for (source, reason) in catalog.diagnostics() {
        let line = format!("{} — {reason}", source.display());
        lines.push('\n');
        lines.push_str(&fusor_agent::tag_escaped(&scanner.redact(&line).text));
    }
    if policy
        .allow
        .iter()
        .chain(&policy.ask)
        .chain(&policy.deny)
        .any(|r| r.tool == "Skill" && r.spec.is_some())
    {
        lines.push_str("\nNamed Skill rules cannot grant access. A plain name in an ask or deny covers all skills. A colon may also match an input parameter.");
    }
}
