//! Choose a critic after the lead is final, independently of delegation.
//! Preview candidates locally before a plan check. Only select a critic with
//! checked access. No client is built here.

pub(crate) mod snapshots;

use fusor_config::Scope;
use fusor_protocol::{Access, ModelRef, ProviderId};
use fusor_provider::catalogue::{MODELS, Tier};
use fusor_provider::models::{same_model, upstream};
use fusor_secrets::Scanner;
use fusor_tui::model_name;

use crate::headless::{
    CriticArgs, CriticControls, ModelChoices, ModelSource, ProviderKeys, ResolvedModel, RoleChoice,
    choose_from,
};
use crate::launch::{model_label, safe_line};
use crate::launch_plan::{Interactive, Prompts};
use crate::setup::display_name;

pub(crate) const UNAVAILABLE: &str = "Critic review is not available in this build.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Selected {
    pub resolved: ResolvedModel,
    pub source: ModelSource,
    pub automatic: bool,
    pub access: Access,
    pub controls: CriticControls,
}

/// One usable route per row, in catalogue order. Within a row try direct first.
fn alternatives<'a>(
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
    pub(crate) fn choose_critic(
        &self,
        lead: &ModelRef,
        args: &CriticArgs,
        available: impl Fn(&ModelRef) -> Result<(), String>,
        refused_alias: impl Fn(&str) -> Option<String>,
        skipped: &mut Vec<String>,
    ) -> Result<(RoleChoice, bool), (ModelSource, String)> {
        let check = |model: &ModelRef| {
            if same_model(lead, model) {
                return Err("must be different from the lead".into());
            }
            available(model)
        };
        let mut automatic = false;
        let choice = choose_from(
            args.choices(self.settings, None),
            Some(&check),
            skipped,
            |name, source| {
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
            },
        )?;
        if let Some(model) = &choice.model
            && choice.source.folder().is_none()
            && let Err(why) = check(&model.model)
        {
            return Err((choice.source, format!("{} {why}", model_name(&model.model))));
        }
        Ok((choice, automatic))
    }
}

impl Interactive<'_> {
    pub(crate) async fn critic(
        &self,
        lead: &ModelRef,
        args: &CriticArgs,
        (keys, scanner): (&ProviderKeys, &Scanner),
        refused_alias: impl Fn(&str) -> Option<String>,
        io: Option<&mut impl Prompts>,
        notes: &mut Vec<String>,
    ) -> Result<Option<Selected>, String> {
        let available = self.selection.available(keys);
        let check = |model: &ModelRef| self.check_folder(model, &available);
        let choices = ModelChoices {
            resuming: self.recorded.is_some(),
            settings: self.settings,
            env: &self.launch.env,
            available: &available,
            flags: self.flags,
        };
        let mut skipped = Vec::new();
        let result = choices.choose_critic(lead, args, check, refused_alias, &mut skipped);
        notes.extend(skipped.iter().map(|s| safe_line(s, scanner)));
        let (model, source, automatic) = match result {
            Ok((choice, automatic)) => (choice.model, choice.source, automatic),
            Err((source, why)) => {
                let (_, file) = model_label(None, &source, &self.launch.paths);
                let reason = safe_line(
                    &format!("Critic from {file}: {}.", why.trim_end_matches('.')),
                    scanner,
                );
                let replaceable = matches!(
                    source,
                    ModelSource::File(Scope::FusorUser, _) | ModelSource::Session
                );
                let Some(io) = io.filter(|_| self.draws && replaceable) else {
                    return Err(reason);
                };
                let replacements = alternatives(lead, &check).collect();
                let model = self.replace_critic(io, reason, replacements).await?;
                (model.map(resolved), ModelSource::Session, false)
            }
        };
        if automatic {
            let explanation = explain(lead, model.as_ref().map(|m| &m.model));
            notes.push(safe_line(&explanation, scanner));
        }
        Ok(model.map(|model| Selected {
            access: self.selection.payer(model.model.provider),
            resolved: model,
            source,
            automatic,
            controls: args.controls(self.settings),
        }))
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
