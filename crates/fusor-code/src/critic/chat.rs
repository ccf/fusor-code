//! Choices made in a running chat. They follow launch's rules for a critic, and
//! `/model save` writes them with the code `fusor setup` and `fusor init` use.

use std::collections::BTreeSet;
use std::sync::Arc;

use fusor_agent::critic::Client;
use fusor_config::{MergedSettings, Saved, Scope};
use fusor_protocol::{Access, Effort, LogEvent, ModelRef, ProviderId};
use fusor_provider::Provider;
use fusor_provider::models::same_model;
use fusor_provider::pricing::PriceTable;
use fusor_secrets::Scanner;
use fusor_tui::{BuildProvider, CriticPick, InUse, ModelRoles, SaveOffer, Unusable, model_name};

use super::{Choice, Refused, Selected, alternatives, explain};
use crate::access::Selection;
use crate::headless::{CriticControls, ModelChoices, ModelSource};
use crate::held::Held;
use crate::launch::{model_label, safe_line};
use crate::launch_plan::{check_candidate, check_plan, shown_path};
use crate::repo_settings::{self, LOCAL};
use crate::{Launch as Process, carry, defaults, first_run};

/// The settings that a repository shares.
const SHARED: &str = ".fusor/settings.json";

type RefusedAlias = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
type NewClient = Box<dyn Fn(&ModelRef, Arc<dyn Provider>) -> Arc<Client> + Send + Sync>;

/// What launch resolved, kept for as long as the chat runs.
pub(crate) struct ChatRoles {
    pub process: Process,
    pub settings: MergedSettings,
    pub selection: Arc<Selection>,
    pub available: BTreeSet<ProviderId>,
    pub prices: Result<PriceTable, String>,
    pub scanner: Arc<Scanner>,
    pub controls: CriticControls,
    pub refused: RefusedAlias,
    pub build: BuildProvider,
    pub client: NewClient,
    /// The managed policy that chose the critic, or turned it off.
    pub fixed: Option<String>,
    pub chosen: Option<String>,
    /// This folder's files are loaded, so its settings may be shared.
    pub loaded: bool,
    /// What the run holds for its new chats, which a save in either place sets.
    pub held: Held,
}

/// Managed policy stays in force for the whole run. A flag only sets where a chat starts.
pub(crate) fn fixed(source: &ModelSource, process: &Process) -> Option<String> {
    matches!(source, ModelSource::File(Scope::Managed, _))
        .then(|| model_label(None, source, &process.paths).1)
}

/// Who pays for a model, or what it lacks: a price, a key or a place on the plan. `key` is
/// whether OpenAI requests moved from the plan to the person's API key.
pub(crate) fn usable(
    model: &ModelRef,
    prices: &Result<PriceTable, String>,
    available: &BTreeSet<ProviderId>,
    selection: &Selection,
    key: bool,
) -> Result<Access, Unusable> {
    let no = |mark, why: String| Err(Unusable { mark, why });
    if let Err(why) = check_candidate(model, prices, available) {
        let priced = prices.as_ref().is_ok_and(|p| p.lookup_ref(model).is_some());
        return if model.provider == ProviderId::Local {
            no("unavailable", why)
        } else if !priced {
            no(
                "no price",
                format!("{why}. Add it to ~/.fusor/prices.json first"),
            )
        } else {
            no("no key", format!("{why}. Add one with fusor setup"))
        };
    }
    if key && model.provider == ProviderId::OpenAi {
        return Ok(Access::Metered);
    }
    if let Err(why) = check_plan(selection, model) {
        let mark = if selection.plan_omits(model) {
            "not on plan"
        } else {
            "unavailable"
        };
        return no(mark, why);
    }
    Ok(selection.payer(model.provider))
}

impl ChatRoles {
    fn safe(&self, text: &str) -> String {
        safe_line(text, &self.scanner)
    }

    /// `key` is whether the person moved OpenAI to their API key in this chat.
    fn usable(&self, model: &ModelRef, key: bool) -> Result<Access, Unusable> {
        usable(model, &self.prices, &self.available, &self.selection, key)
    }

    /// `leaving` still leads until a change that waits.
    fn check(
        &self,
        leaving: Option<&ModelRef>,
        key: bool,
    ) -> impl Fn(&ModelRef) -> Result<(), String> {
        move |model| {
            if leaving.is_some_and(|lead| same_model(lead, model)) {
                return Err("is still the lead".into());
            }
            self.usable(model, key).map(drop).map_err(|no| no.why)
        }
    }

    /// Settings read before `target` that would still choose another model next time.
    fn overrides(&self, target: Scope, models: &Models, effort: Option<Effort>) -> Vec<String> {
        let [(_, lead), (_, sidekick), (_, critic)] = models;
        let effort = effort.map(|e| e.as_str().to_owned());
        let mut lines = Vec::new();
        for (saved, value) in [
            (Saved::LeadModel, lead),
            (Saved::SidekickModel, sidekick),
            (Saved::CriticModel, critic),
            (Saved::LeadEffort, &effort),
            (Saved::SidekickEffort, &effort),
        ] {
            let (Some(value), Some((first, imported))) =
                (value, self.settings.read_before(target, saved))
            else {
                continue;
            };
            if first.value == value {
                continue;
            }
            let source = ModelSource::File(first.scope, first.file.into());
            let file = model_label(None, &source, &self.process.paths).1;
            let key = match saved {
                Saved::LeadModel => "lead.model",
                Saved::SidekickModel => "sidekick.model",
                Saved::CriticModel => "critic.model",
                Saved::LeadEffort | Saved::SidekickEffort => first.pointer.trim_start_matches('/'),
            };
            let under = if imported {
                ", under importedFolders"
            } else {
                ""
            };
            // Policy comes before a save in this run as well.
            let when = match first.scope {
                Scope::Managed => "",
                _ => "After this run, ",
            };
            let line = format!(
                "{when}{file} still sets {key} to {} here{under}.",
                first.value
            );
            // One `pairEffort` sets both roles.
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        lines
    }

    fn for_me(&self, in_use: &InUse, models: &Models) -> SaveOffer {
        let dir = self.process.paths.fusor_dir.clone();
        let file = shown_path(&dir.join("settings.json"), &self.process.paths.home);
        let lines = defaults::preview_models(&dir, models.clone(), in_use.effort)
            .map_err(carry::error)
            .map(|mut lines| {
                lines.extend(self.overrides(Scope::FusorUser, models, in_use.effort));
                lines.iter().map(|l| self.safe(l)).collect()
            })
            .map_err(|e| self.safe(&e));
        let (in_use, saved) = (in_use.clone(), file.clone());
        let scanner = self.scanner.clone();
        SaveOffer {
            label: "Save for me",
            file,
            lines,
            save: Box::new(move || {
                let sidekick = in_use.sidekick.as_ref().map(ToString::to_string);
                defaults::write_personal(
                    &dir,
                    &defaults::Personal {
                        lead: Some(&in_use.lead),
                        sidekick: sidekick.as_deref(),
                        critic: in_use.critic.as_deref(),
                        pair_effort: in_use.effort,
                    },
                )
                .map_err(|e| safe_line(&carry::error(e), &scanner))?;
                Ok(vec![format!("Saved {saved}.")])
            }),
        }
    }

    fn for_repository(&self, in_use: &InUse, models: &Models) -> Option<SaveOffer> {
        let trust = trusted(&self.process);
        if !self.loaded || trust == Ok(false) {
            return None;
        }
        let paths = &self.process.paths;
        let preview = trust.and_then(|_| {
            repo_settings::check_targets(paths)?;
            let tracked = repo_settings::tracked(&paths.project_root)?;
            let [(_, lead), (_, sidekick), (_, critic)] = models.clone();
            let lead = lead.expect("a chat always has a lead");
            let preview = repo_settings::Choices::in_use(lead, sidekick, critic, in_use.effort)
                .preview(paths, &self.scanner)?;
            let mut lines = preview.lines().to_vec();
            lines.extend(self.overrides(Scope::FusorProject, models, in_use.effort));
            lines.push(format!(
                "Git ignore rules: /{LOCAL} is added to .gitignore if needed."
            ));
            if tracked {
                lines.push(format!(
                    "{LOCAL} is already tracked. An ignore entry cannot untrack it."
                ));
            }
            Ok((lines, preview))
        });
        let (lines, preview) = match preview {
            Ok((lines, preview)) => (Ok(lines), Some(preview)),
            Err(e) => (Err(self.safe(&e)), None),
        };
        let process = copy(&self.process);
        let scanner = self.scanner.clone();
        Some(SaveOffer {
            label: "Save for this repository",
            file: SHARED.into(),
            lines: lines.map(|l| l.iter().map(|l| self.safe(l)).collect()),
            save: Box::new(move || {
                let Some(preview) = &preview else {
                    return Err("Nothing was written.".into());
                };
                // The folder may have changed while the choice was on screen.
                let saved = trusted(&process).and_then(|trusted| {
                    if trusted {
                        preview.save(&process.paths)
                    } else {
                        Err("Folder trust changed. Nothing was written. Review the folder and run `fusor trust`.".into())
                    }
                });
                match saved {
                    // The files have the models now, so this is no failed save.
                    Ok((mut lines, ignored)) => {
                        lines.extend(ignored.err());
                        Ok(lines.iter().map(|l| safe_line(l, &scanner)).collect())
                    }
                    Err(e) => Err(safe_line(&e, &scanner)),
                }
            }),
        })
    }
}

/// `auto` picks for the lead that a waiting change brings, and leaves out both.
fn leads<'a>(
    lead: &'a ModelRef,
    next: Option<&'a ModelRef>,
) -> (&'a ModelRef, Option<&'a ModelRef>) {
    next.map_or((lead, None), |next| (next, Some(lead)))
}

type Models = [(&'static str, Option<String>); 3];

fn trusted(process: &Process) -> Result<bool, String> {
    let store = first_run::load_store(&process.paths)?;
    repo_settings::trusted(&store, &process.paths, &process.fs)
}

fn copy(process: &Process) -> Process {
    Process {
        env: process.env.clone(),
        fs: process.fs.clone(),
        paths: process.paths.clone(),
    }
}

/// Only the host and optional port belong in the chat, including before
/// the supervisor restarts a task on resume.
pub(crate) fn gateway(
    settings: &MergedSettings,
    provider: ProviderId,
    scanner: &Scanner,
) -> Option<String> {
    use url::Position::{AfterPort, BeforeHost};

    let url = settings.base_url(provider.as_str())?;
    Some(safe_line(&url[BeforeHost..AfterPort], scanner))
}

impl ModelRoles for ChatRoles {
    fn gateway(&self, provider: ProviderId) -> Option<String> {
        gateway(&self.settings, provider, &self.scanner)
    }

    fn fixed(&self) -> Option<String> {
        self.fixed.as_deref().map(|s| self.safe(s))
    }

    fn chosen(&self) -> Option<String> {
        self.chosen.clone()
    }

    fn usable(&self, model: &ModelRef, key: bool) -> Result<Access, Unusable> {
        self.usable(model, key).map_err(|no| Unusable {
            why: self.safe(&no.why),
            ..no
        })
    }

    fn auto(&self, lead: &ModelRef, next: Option<&ModelRef>, key: bool) -> Option<ModelRef> {
        let (lead, leaving) = leads(lead, next);
        alternatives(lead, &self.check(leaving, key)).next()
    }

    fn choose(
        &self,
        name: &str,
        lead: &ModelRef,
        next: Option<&ModelRef>,
        key: Option<Arc<dyn Provider>>,
    ) -> Result<CriticPick, String> {
        let choices = ModelChoices {
            session_sidekick: None,
            resuming: false,
            flags: (None, None),
            settings: &self.settings,
            env: &self.process.env,
            available: &self.available,
        };
        // A name is checked against the lead in use. The chat checks the one that waits.
        let (lead, leaving) = leads(lead, next.filter(|_| name == "auto"));
        let refuse = |why: &str| self.safe(&format!("{}.", why.trim_end_matches('.')));
        let (choice, automatic) = choices
            .choose_critic(
                lead,
                std::iter::once((name, ModelSource::Session)),
                self.check(leaving, key.is_some()),
                &self.refused,
                &mut Vec::new(),
            )
            .map_err(|Refused { model, why, .. }| match model {
                Some(m) => refuse(&format!("{} {why}", model_name(&m.model))),
                None => refuse(&why),
            })?;
        let mut client = None;
        let selected = match choice.model {
            None => None,
            Some(resolved) => {
                let model = &resolved.model;
                let access = self
                    .usable(model, key.is_some())
                    .map_err(|no| refuse(&no.why))?;
                let provider = match key.filter(|key| key.id() == model.provider) {
                    Some(key) => key,
                    None => (self.build)(model.provider).map_err(|why| refuse(&why))?,
                };
                client = Some((self.client)(model, provider));
                Some(Selected { resolved, access })
            }
        };
        let choice = Choice {
            selected,
            source: ModelSource::Session,
            automatic,
            controls: self.controls,
        };
        let event = choice
            .event(&self.process.paths, &self.scanner)
            .expect("a session choice is always recorded");
        Ok(CriticPick {
            note: automatic.then(|| self.safe(&explain(lead, choice.model()))),
            choice: choice.role(&self.process.paths, &self.scanner),
            client,
            event,
        })
    }

    fn save(&self, in_use: &InUse) -> Vec<SaveOffer> {
        let models = [
            ("lead", Some(in_use.lead.to_string())),
            (
                "sidekick",
                in_use.sidekick.as_ref().map(ToString::to_string),
            ),
            ("critic", in_use.critic.clone()),
        ];
        let paths = &self.process.paths;
        let shared = self.for_repository(in_use, &models);
        let shared = shared.map(|offer| (offer, paths.project_root.join(SHARED)));
        std::iter::once((
            self.for_me(in_use, &models),
            paths.fusor_dir.join("settings.json"),
        ))
        .chain(shared)
        .map(|(offer, file)| {
            let (save, held, in_use) = (offer.save, self.held.clone(), in_use.clone());
            let save = Box::new(move || save().inspect(|_| held.saved(&in_use, &file)));
            SaveOffer { save, ..offer }
        })
        .collect()
    }
}

/// What the person or their settings asked for, `None` when nothing did.
pub(crate) fn asked(event: Option<&LogEvent>) -> Option<String> {
    match event? {
        LogEvent::CriticChanged { choice, .. } => Some(choice.clone()),
        _ => None,
    }
}
