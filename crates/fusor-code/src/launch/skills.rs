//! Use the same read checks for headers in a launch and in an offline report.

use super::*;
use fusor_config::skills::{Kind, SkillCatalog};
use fusor_policy::{Policy, ToolCall, evaluate};
use fusor_protocol::Decision;

pub(crate) fn discover_skills(
    launch: &Process,
    settings: &MergedSettings,
    trust: TrustState,
    policy: &Policy,
    overlay: Arc<PolicyOverlay>,
) -> SkillCatalog {
    let base = policy.clone();
    let cwd = launch.paths.cwd.clone();
    SkillCatalog::new(
        &launch.paths,
        &launch.fs,
        trust,
        settings,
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
        }),
    )
}

pub(super) fn report(
    catalog: &SkillCatalog,
    policy: &Policy,
    scanner: &Scanner,
    lines: &mut String,
) {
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
