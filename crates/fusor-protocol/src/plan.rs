//! The append-only plan: entries in the journal, folded into each step's current state.

use std::fmt::Write as _;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::task::StepId;

/// One plan entry. Reversals are appended, never edits. The runtime writes entries and sets
/// their step IDs and `lead_owned`. It derives a closed `JsonSchema` only so that
/// `task::parse_model_input` can check it and tests can exercise the walk on an internally
/// tagged enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PlanEntry {
    Add {
        step: StepId,
        text: String,
        security_sensitive: bool,
        #[serde(default)]
        lead_owned: bool,
    },
    Supersede {
        step: StepId,
        by: Option<StepId>,
        reason: String,
    },
    /// Revokes a poisoned entry: its text leaves every later sidekick prefix and every
    /// rendering of the plan.
    Retract { step: StepId, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Active,
    Superseded,
    Retracted,
}

/// A step as the entries so far leave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    pub step: StepId,
    pub text: String,
    pub security_sensitive: bool,
    pub lead_owned: bool,
    pub status: StepStatus,
    /// Set by a `Supersede` that names a replacement.
    pub superseded_by: Option<StepId>,
    /// The reason of the `Supersede` or `Retract` that ended the step.
    pub reason: Option<String>,
}

/// The plan folded from its entries, with steps in the order they were added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    steps: Vec<PlanStep>,
}

impl Plan {
    /// Applies `entries` in order. A second `Add` of a step, or a `Supersede` or `Retract`
    /// of a step not yet added, is ignored. `Retract` overrides `Supersede`, and a retracted
    /// step stays retracted.
    pub fn fold(entries: &[PlanEntry]) -> Plan {
        let mut plan = Plan::default();
        for entry in entries {
            match entry {
                PlanEntry::Add {
                    step,
                    text,
                    security_sensitive,
                    lead_owned,
                } => {
                    if plan.step(*step).is_none() {
                        plan.steps.push(PlanStep {
                            step: *step,
                            text: text.clone(),
                            security_sensitive: *security_sensitive,
                            lead_owned: *lead_owned,
                            status: StepStatus::Active,
                            superseded_by: None,
                            reason: None,
                        });
                    }
                }
                PlanEntry::Supersede { step, by, reason } => {
                    if let Some(s) = plan.step_mut(*step)
                        && s.status == StepStatus::Active
                    {
                        s.status = StepStatus::Superseded;
                        s.superseded_by = *by;
                        s.reason = Some(reason.clone());
                    }
                }
                PlanEntry::Retract { step, reason } => {
                    if let Some(s) = plan.step_mut(*step)
                        && s.status != StepStatus::Retracted
                    {
                        s.status = StepStatus::Retracted;
                        s.reason = Some(reason.clone());
                    }
                }
            }
        }
        plan
    }

    pub fn steps(&self) -> &[PlanStep] {
        &self.steps
    }

    pub fn step(&self, step: StepId) -> Option<&PlanStep> {
        self.steps.iter().find(|s| s.step == step)
    }

    fn step_mut(&mut self, step: StepId) -> Option<&mut PlanStep> {
        self.steps.iter_mut().find(|s| s.step == step)
    }

    /// The plan as a sidekick sees it: active steps that are not security-sensitive, in
    /// order, one per line, without step IDs.
    pub fn sidekick_prefix(&self) -> String {
        let mut out = String::new();
        for s in &self.steps {
            if s.status == StepStatus::Active && !s.security_sensitive {
                let _ = writeln!(out, "- {}", s.text);
            }
        }
        out
    }

    /// The plan as `Plan show` renders it. A retracted step's text is replaced by
    /// `[retracted: <reason>]`.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for s in &self.steps {
            let reason = s.reason.as_deref().unwrap_or("");
            let _ = match s.status {
                StepStatus::Active => writeln!(out, "{} {}", s.step, s.text),
                StepStatus::Superseded => match s.superseded_by {
                    Some(by) => {
                        writeln!(out, "{} [superseded by {by}: {reason}] {}", s.step, s.text)
                    }
                    None => writeln!(out, "{} [superseded: {reason}] {}", s.step, s.text),
                },
                StepStatus::Retracted => writeln!(out, "{} [retracted: {reason}]", s.step),
            };
        }
        out
    }
}
