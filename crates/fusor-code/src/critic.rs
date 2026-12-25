//! Choose a critic after the lead is final, independently of delegation.
//! Preview candidates locally before a plan check. Only select a critic with
//! checked access. No client is built here.

pub(crate) mod chat;
pub(crate) mod snapshots;

use fusor_config::{ConfigPaths, Scope};
use fusor_protocol::critic::Depth;
use fusor_protocol::{Access, LogEvent, ModelRef, ProviderId};
use fusor_provider::catalogue::{MODELS, Tier};
use fusor_provider::models::{same_model, upstream};
use fusor_secrets::Scanner;
use fusor_store::LogRecord;
use fusor_tui::{FirstCritic, FirstRole, ModelChoice, Refusal, model_name};

use crate::headless::{
    CriticArgs, CriticControls, CriticDepth, ModelChoices, ModelSource, OwnChoice, ProviderKeys,
    ResolvedModel, RoleChoice, choose_from,
};
use crate::launch::{model_label, safe_line};
use crate::launch_plan::{Interactive, Prompts};
use crate::setup::display_name;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Selected {
    pub resolved: ResolvedModel,
    pub access: Access,
}

/// An explicit None and an automatic choice with no available model have
/// different meanings on resume, even though neither enables review now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub selected: Option<Selected>,
    pub source: ModelSource,
    pub automatic: bool,
    pub controls: CriticControls,
}

impl Choice {
    pub fn model(&self) -> Option<&ModelRef> {
        self.selected.as_ref().map(|s| &s.resolved.model)
    }

    pub fn depth(&self) -> Depth {
        match self.controls.depth {
            CriticDepth::Context => Depth::Context,
            CriticDepth::Diff => Depth::Diff,
        }
    }

    pub fn role(&self, paths: &ConfigPaths, scanner: &Scanner) -> fusor_tui::CriticChoice {
        let (_, source) = model_label(self.model(), &self.source, paths);
        let source = safe_line(&source, scanner);
        let Some(selected) = &self.selected else {
            return fusor_tui::CriticChoice::Off(source);
        };
        fusor_tui::CriticChoice::Active(fusor_tui::CriticRole {
            model: selected.resolved.model.clone(),
            source,
            access: selected.access,
            depth: self.depth(),
        })
    }

    pub fn event(&self, paths: &ConfigPaths, scanner: &Scanner) -> Option<LogEvent> {
        // Omission inherits on the next launch. Never turn the built-in
        // fallback into a deliberate session choice.
        if self.source == ModelSource::Default {
            return None;
        }
        let model = self.model();
        let (_, source) = model_label(model, &self.source, paths);
        Some(LogEvent::CriticChanged {
            choice: if self.automatic {
                "auto".into()
            } else if let Some(s) = &self.selected {
                let suffix = if s.resolved.one_m { "[1m]" } else { "" };
                format!("{}{suffix}", s.resolved.model)
            } else {
                "none".into()
            },
            source: safe_line(&source, scanner),
            model: model.cloned(),
            depth: self.depth(),
            destination: model.map(|m| fusor_tui::sent_to(&fusor_provider::Destination::of(m))),
            payer: self.selected.as_ref().map(|s| s.access),
        })
    }
}

/// A choice from a source that cannot fall through. Keep the model when it
/// resolved, so a report can still name it.
pub(crate) struct Refused {
    pub source: ModelSource,
    pub model: Option<ResolvedModel>,
    pub why: String,
}

impl Refused {
    /// Only the person's own choice can be replaced by an answer.
    pub fn replaceable(&self) -> bool {
        matches!(
            self.source,
            ModelSource::File(Scope::FusorUser, _) | ModelSource::Session
        )
    }

    pub fn reason(&self, paths: &ConfigPaths, scanner: &Scanner) -> String {
        let why = self.model.as_ref().map_or_else(
            || self.why.clone(),
            |m| format!("{} {}", model_name(&m.model), self.why),
        );
        let (_, file) = model_label(None, &self.source, paths);
        safe_line(
            &format!("Critic from {file}: {}.", why.trim_end_matches('.')),
            scanner,
        )
    }
}

/// Keep the last choice, never the previous payer, depth or round allowance.
pub(crate) fn recorded(log: &[LogRecord]) -> Option<&str> {
    log.iter().rev().find_map(|r| match &r.event {
        LogEvent::CriticChanged { choice, .. } => Some(choice.as_str()),
        _ => None,
    })
}

/// One usable route per row, in catalogue order. Within a row try direct first.
pub(crate) fn alternatives<'a>(
    lead: &'a ModelRef,
    check: &'a impl Fn(&ModelRef) -> Result<(), String>,
) -> impl Iterator<Item = ModelRef> + 'a {
    [false, true].into_iter().flat_map(move |same_provider| {
        MODELS
            .iter()
            .filter(move |row| {
                row.tier == Tier::Lead && (row.direct.0.as_str() == upstream(lead)) == same_provider
            })
            .filter_map(move |row| {
                row.references()
                    .map(|(provider, id)| ModelRef {
                        provider,
                        model: id.into(),
                    })
                    .find(|m| !same_model(lead, m) && check(m).is_ok())
            })
    })
}

pub(crate) fn explain(lead: &ModelRef, chosen: Option<&ModelRef>) -> String {
    let Some(model) = chosen else {
        return "Critic off. No other lead-tier model is available.".into();
    };
    let name = model_name(model);
    if upstream(lead) == upstream(model) {
        return format!("Chose {name} because no other provider has an available lead-tier model.");
    }
    let vendor = |m: &ModelRef| {
        let vendor = upstream(m);
        if vendor.is_empty() {
            return display_name(m.provider).to_owned();
        }
        ProviderId::ALL
            .into_iter()
            .find(|id| id.as_str() == vendor)
            .map_or_else(|| vendor.to_owned(), |id| display_name(id).to_owned())
    };
    format!(
        "Chose {name} because it’s available from {} and your lead uses {}.",
        vendor(model),
        vendor(lead)
    )
}

/// The critic that a launch led by one model would start with, for the model screen. `asks` is
/// when Fusor asks for another one if the person's own cannot review.
pub(crate) fn beside(
    lead: &ModelRef,
    chosen: Result<(RoleChoice, bool), Refused>,
    skipped: &[String],
    asks: &str,
    paths: &ConfigPaths,
    scanner: &Scanner,
) -> FirstCritic {
    let skipped = skipped.iter();
    let skipped = skipped.map(|s| safe_line(&format!("Critic not used: {s}"), scanner));
    let mut notes: Vec<_> = skipped.collect();
    let by = |source: &ModelSource| safe_line(&model_label(None, source, paths).1, scanner);
    let (choice, by, refusal) = match chosen {
        Ok((choice, _)) if choice.source == ModelSource::Default => {
            let role = FirstRole::Free(ModelChoice::None);
            return FirstCritic {
                role,
                refusal: None,
                notes,
            };
        }
        Ok((choice, automatic)) => {
            let model = choice.model.map(|m| ModelChoice::Model(m.model));
            let named = if automatic {
                ModelChoice::Auto
            } else {
                model.unwrap_or(ModelChoice::None)
            };
            (named, by(&choice.source), None)
        }
        Err(refused) => {
            let refusal = if refused.replaceable() {
                let reason = refused.reason(paths, scanner);
                let until = match &refused.model {
                    Some(m) if same_model(lead, &m.model) => "critic.model or the lead changes",
                    Some(_) => "it can run or critic.model changes",
                    None => "critic.model changes",
                };
                notes.push(format!(
                    "{reason} Fusor asks for another one {asks} until {until}."
                ));
                Refusal::Asks
            } else {
                Refusal::Stops
            };
            let by = by(&refused.source);
            let model = refused.model.map(|m| ModelChoice::Model(m.model));
            (model.unwrap_or(ModelChoice::Open), by, Some(refusal))
        }
    };
    FirstCritic {
        role: FirstRole::Set { choice, by },
        refusal,
        notes,
    }
}

fn resolved(model: ModelRef) -> ResolvedModel {
    ResolvedModel {
        model,
        one_m: false,
        unsupported: None,
    }
}

impl ModelChoices<'_> {
    /// Apply the same precedence, alias and fallback rules to a local preview
    /// and to the final choice with exact plan membership.
    pub(crate) fn choose_critic<'a>(
        &self,
        lead: &ModelRef,
        sources: impl Iterator<Item = (&'a str, ModelSource)>,
        available: impl Fn(&ModelRef) -> Result<(), String>,
        refused_alias: impl Fn(&str) -> Option<String>,
        skipped: &mut Vec<String>,
    ) -> Result<(RoleChoice, bool), Refused> {
        let check = |model: &ModelRef| {
            if same_model(lead, model) {
                return Err("must be different from the lead".into());
            }
            available(model)
        };
        let mut automatic = false;
        let choice = choose_from(sources, Some(&check), skipped, |name, source| {
            automatic = name == Some("auto");
            let model = match name {
                None | Some("none") => None,
                Some("auto") => alternatives(lead, &available).next().map(resolved),
                Some(name) => {
                    if let Some(reason) = refused_alias(name) {
                        return Err(reason);
                    }
                    Some(self.named(name, &source).map_err(|e| e.to_string())?)
                }
            };
            Ok(RoleChoice {
                model,
                source,
                label: None,
            })
        })
        .map_err(|(source, why)| Refused {
            source,
            model: None,
            why,
        })?;
        if let Some(model) = &choice.model
            && choice.source.folder().is_none()
            && let Err(why) = check(&model.model)
        {
            return Err(Refused {
                source: choice.source,
                model: choice.model,
                why,
            });
        }
        Ok((choice, automatic))
    }
}

impl Interactive<'_> {
    pub(crate) async fn critic(
        &self,
        lead: &ModelRef,
        (args, session): (&CriticArgs, Option<OwnChoice<'_>>),
        (keys, scanner): (&ProviderKeys, &Scanner),
        refused_alias: impl Fn(&str) -> Option<String>,
        io: Option<&mut impl Prompts>,
        (diagnostics, notes): (&mut Vec<String>, &mut Vec<String>),
    ) -> Result<Choice, String> {
        let available = self.selection.available(keys);
        let check = |model: &ModelRef| self.check_folder(model, &available);
        let choices = ModelChoices {
            session_sidekick: self.recorded_sidekick,
            resuming: self.recorded.is_some(),
            settings: self.settings,
            env: &self.launch.env,
            available: &available,
            flags: self.flags,
        };
        let mut skipped = Vec::new();
        let result = choices.choose_critic(
            lead,
            args.choices(self.settings, session),
            check,
            refused_alias,
            &mut skipped,
        );
        // These lines start with arbitrary text supplied by a folder.
        // Keep them apart from explanations of the actual critic choice.
        diagnostics.extend(skipped.iter().map(|s| safe_line(s, scanner)));
        let (model, source, automatic) = match result {
            Ok((choice, automatic)) => (choice.model, choice.source, automatic),
            Err(refused) => {
                let reason = refused.reason(&self.launch.paths, scanner);
                let Some(io) = io.filter(|_| self.draws && refused.replaceable()) else {
                    return Err(reason);
                };
                if self.recorded.is_some() && io.models().answered_critic(&reason) {
                    // Nothing here is the session's choice, so its log gets none.
                    notes.push(format!("{reason} This session has no critic."));
                    (None, ModelSource::Default, false)
                } else {
                    let replacements = alternatives(lead, &check).collect();
                    let question = reason.clone();
                    let model = self.replace_critic(io, question, replacements).await?;
                    io.models().answer_critic(self, &reason, model.as_ref());
                    (model.map(resolved), ModelSource::Session, false)
                }
            }
        };
        if automatic {
            let explanation = explain(lead, model.as_ref().map(|m| &m.model));
            notes.push(safe_line(&explanation, scanner));
        }
        Ok(Choice {
            selected: model.map(|resolved| Selected {
                access: self.selection.payer(resolved.model.provider),
                resolved,
            }),
            source,
            automatic,
            controls: args.controls(self.settings),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unqualified_router_id_still_names_the_route_in_the_explanation() {
        let lead = ModelRef {
            provider: ProviderId::OpenRouter,
            model: "custom".into(),
        };
        let critic = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6.3-astra".into(),
        };
        assert!(explain(&lead, Some(&critic)).contains("your lead uses OpenRouter."));
    }
}
