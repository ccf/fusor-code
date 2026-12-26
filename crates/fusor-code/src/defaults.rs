//! Model defaults shared by setup and interactive launch.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fusor_config::{MergedSettings, ReadFs, Scope, Setting, StdFs};
use fusor_protocol::{AgentRole, Effort, ModelRef, ProviderId};
use fusor_provider::catalogue::{MODELS, Tier};
use fusor_provider::pairing::suggest;
use fusor_secrets::Scanner;
use fusor_supervisor::profile::LevelName;
use fusor_tui::{
    FirstAnswer, FirstModels, FirstPicks, FirstRole, FirstScreen, ModelChoice, Refusal, Unusable,
    shown_safely,
};
use serde_json::{Value, json};

use crate::critic::{self, chat};
use crate::headless::{ModelChoices, ModelError, ModelSource, Models, run_profile, with_flag};
use crate::held::Answered;
use crate::launch::{model_label, safe_line};
use crate::launch_plan::{First, Interactive, Pair, Prompts, Settled, plan_note, shown_path};
use crate::{credentials, exit};

#[derive(Debug)]
pub(crate) enum NotSaved {
    NotAnObject(PathBuf),
    /// `lead`, `sidekick` or `critic` is in the file and is not an object.
    KeyNotAnObject(PathBuf, &'static str),
    /// The file has gained a value for this key that the person was not shown.
    Taken(PathBuf, &'static str),
    Io(PathBuf, io::Error),
    /// The settings are saved. Only the record of what was carried over is not.
    Record(PathBuf, io::Error),
}

/// The choices to save. The file keeps what it says about each one left `None`.
#[derive(Default)]
pub(crate) struct Personal<'a> {
    pub lead: Option<&'a ModelRef>,
    /// A full reference, or a deliberate `none`.
    pub sidekick: Option<&'a str>,
    /// A full reference, or a deliberate `auto` or `none`.
    pub critic: Option<&'a str>,
    /// The effort asked of both the lead and the sidekick.
    pub pair_effort: Option<Effort>,
}

/// Merge into the file as it stands at the answer, never the launch's settings.
pub(crate) fn write_personal(fusor_dir: &Path, choices: &Personal<'_>) -> Result<(), NotSaved> {
    write(fusor_dir, choices, false)
}

/// `write_personal` for values that were not in the file when the person chose. It replaces
/// none that has come since, or that launch could not read and so did not show. A value that
/// settings read as unset was shown so, and is replaced.
pub(crate) fn write_unset(fusor_dir: &Path, choices: &Personal<'_>) -> Result<(), NotSaved> {
    write(fusor_dir, choices, true)
}

fn claude_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude")
        })
}

/// Turn a skill or command on or off for this person, by name, in the file as it stands.
pub(crate) fn switch_extension(fusor_dir: &Path, name: &str, on: bool) -> Result<(), String> {
    let saved = SettingsLock::acquire(fusor_dir).and_then(|lock| {
        lock.update_settings(&claude_dir(), |doc, file| {
            let bad = || NotSaved::KeyNotAnObject(file.to_owned(), "skills");
            let skills = doc.entry("skills").or_insert_with(|| json!({}));
            let skills = skills.as_object_mut().ok_or_else(bad)?;
            let entry = skills.entry(name).or_insert_with(|| json!({}));
            let entry = entry.as_object_mut().ok_or_else(bad)?;
            entry.insert("enabled".into(), json!(on));
            Ok(())
        })
    });
    saved.map_err(|e| match e {
        NotSaved::NotAnObject(file) => format!("{} is not a JSON object", file.display()),
        NotSaved::KeyNotAnObject(file, key) | NotSaved::Taken(file, key) => {
            format!("{key} in {} is not as Fusor writes it", file.display())
        }
        NotSaved::Io(file, e) | NotSaved::Record(file, e) => format!("{}: {e}", file.display()),
    })
}

/// The one writer of the file.
fn write(fusor_dir: &Path, choices: &Personal<'_>, unset: bool) -> Result<(), NotSaved> {
    SettingsLock::acquire(fusor_dir)?.update_settings(&claude_dir(), |doc, file| {
        // None of these names a model, so the screen has shown a role that holds one as not
        // chosen.
        let open = |old: &Value| {
            old.as_str()
                .is_none_or(|name| matches!(name, "default" | "opusplan"))
        };
        let taken = |old: Option<&Value>, new: &Value, key| match old {
            Some(old) if unset && !open(old) && old != new => {
                Err(NotSaved::Taken(file.to_owned(), key))
            }
            _ => Ok(()),
        };
        let lead = doc.get("lead").and_then(|lead| lead.get("model"));
        if let Some(lead) = choices.lead.filter(|_| !lead.is_some_and(Value::is_string)) {
            // The lead's other spelling, read only without the first.
            taken(doc.get("model"), &json!(lead.to_string()), "model")?;
        }
        for (key, model) in [
            ("lead", choices.lead.map(ToString::to_string)),
            ("sidekick", choices.sidekick.map(str::to_owned)),
            ("critic", choices.critic.map(str::to_owned)),
        ] {
            let Some(model) = model else { continue };
            let entry = doc.entry(key).or_insert_with(|| json!({}));
            // Something else under that name is the person's own text. It is not replaced.
            if !entry.is_object() {
                return Err(NotSaved::KeyNotAnObject(file.to_owned(), key));
            }
            taken(entry.get("model"), &json!(model), key)?;
            entry["model"] = json!(model);
        }
        if let Some(effort) = choices.pair_effort {
            // A value that is no effort is read as unset, and the first that is one counts.
            let known = |old: &&Value| serde_json::from_value::<Effort>((*old).clone()).is_ok();
            let mut keys = ["pairEffort", "effortLevel"].into_iter();
            let read = keys.find_map(|key| Some((key, doc.get(key).filter(known)?)));
            if let Some((key, old)) = read {
                taken(Some(old), &json!(effort), key)?;
            }
            doc.insert("pairEffort".into(), json!(effort));
        }
        Ok(())
    })
}

/// What [`write_personal`] would change, read without the lock.
pub(crate) fn preview_models(
    fusor_dir: &Path,
    models: [(&'static str, Option<String>); 3],
    pair_effort: Option<Effort>,
) -> Result<Vec<String>, NotSaved> {
    let file = fusor_dir.join("settings.json");
    let doc = match fs::read(&file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(doc)) => doc,
            _ => return Err(NotSaved::NotAnObject(file)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(NotSaved::Io(file, e)),
    };
    let line = |key: &str, old: Option<&Value>, new: Value| match old {
        Some(old) if *old == new => format!("{key}: {new} (unchanged)"),
        Some(old) => format!("{key}: {old} -> {new}"),
        None => format!("{key}: {new}"),
    };
    let mut lines = Vec::new();
    for (key, model) in models {
        let Some(model) = model else { continue };
        if doc.get(key).is_some_and(|v| !v.is_object()) {
            return Err(NotSaved::KeyNotAnObject(file, key));
        }
        let old = doc.get(key).and_then(|v| v.get("model"));
        lines.push(line(&format!("{key}.model"), old, json!(model)));
    }
    if let Some(effort) = pair_effort {
        lines.push(line("pairEffort", doc.get("pairEffort"), json!(effort)));
    }
    Ok(lines)
}

/// Lock the stable directory, since both JSON files are replaced by rename.
/// Opening a fresh descriptor makes writers in this process serialize too.
/// Never hold the lock while asking a question or checking a provider.
pub(crate) struct SettingsLock<'a> {
    dir: &'a Path,
    _lock: fs::File,
    pub reader: StdFs,
}

impl<'a> SettingsLock<'a> {
    pub fn acquire(dir: &'a Path) -> Result<Self, NotSaved> {
        let failed = |e| NotSaved::Io(dir.into(), e);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(failed)?;
        let lock = fs::File::open(dir).map_err(failed)?;
        fusor_config::lock_settings_exclusive(&lock, dir).map_err(failed)?;
        let env = ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "HOME"]
            .into_iter()
            .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
            .collect();
        Ok(Self {
            dir,
            _lock: lock,
            reader: StdFs::new(&env),
        })
    }

    pub fn update_settings(
        &self,
        claude_dir: &Path,
        edit: impl FnOnce(&mut serde_json::Map<String, Value>, &Path) -> Result<(), NotSaved>,
    ) -> Result<(), NotSaved> {
        let path = self.dir.join("settings.json");
        // The rename for a linked file replaces its target. The guard below
        // excludes Claude files. A link that names nothing resolves to
        // itself, so the new file takes its place.
        let file = fs::canonicalize(&path).unwrap_or(path);
        let failed = |e| NotSaved::Io(file.clone(), e);
        if is_claude_path(&file, claude_dir) {
            return Err(failed(io::Error::other(
                "refusing to write to Claude Code's files",
            )));
        }
        let (mut doc, mode) = match self.reader.read(&file) {
            Ok(bytes) => {
                let Ok(Value::Object(doc)) = serde_json::from_slice(&bytes) else {
                    return Err(NotSaved::NotAnObject(file));
                };
                (
                    doc,
                    fs::metadata(&file).map_err(failed)?.permissions().mode() & 0o777,
                )
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Default::default(), 0o600),
            Err(e) => return Err(failed(e)),
        };
        let previous = doc.clone();
        edit(&mut doc, &file)?;
        if previous == doc {
            return Ok(());
        }
        let mut bytes = serde_json::to_vec_pretty(&doc).expect("a map serializes");
        bytes.push(b'\n');
        if mode == 0o600 {
            return credentials::write_whole(&file, &bytes, mode).map_err(failed);
        }
        // write_whole creates with the process umask. Restore an existing file's
        // other permissions before the final rename, so even a failed chmod
        // leaves the original intact. Both names are beside the resolved target.
        let id = getrandom::u64().map_err(|e| failed(io::Error::other(e.to_string())))?;
        let staged = file.with_file_name(format!(".settings-{id:016x}"));
        credentials::write_whole(&staged, &bytes, 0o600).map_err(failed)?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(mode))
            .and_then(|()| fs::rename(&staged, &file))
            .inspect_err(|_| {
                let _ = fs::remove_file(&staged);
            })
            .map_err(failed)
    }
}

pub(crate) fn is_claude_path(file: &Path, claude_dir: &Path) -> bool {
    let parent = file.parent().unwrap_or(file);
    let resolved = fs::canonicalize(parent).unwrap_or_else(|_| parent.into());
    resolved
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".claude"))
        || resolved.starts_with(fs::canonicalize(claude_dir).unwrap_or_else(|_| claude_dir.into()))
        || fs::canonicalize(claude_dir.join("settings.json")).is_ok_and(|p| p == file)
}

/// A role that a flag or a file chose already, for the screen.
fn set(choice: Option<&ModelRef>, by: String) -> FirstRole {
    let choice = choice.map_or(ModelChoice::None, |m| ModelChoice::Model(m.clone()));
    FirstRole::Set { choice, by }
}

fn setting_source<T>(setting: &Setting<'_, T>) -> ModelSource {
    ModelSource::File(setting.scope, setting.file.into())
}

/// Whether the screen would have a model that can run.
pub(crate) fn any_model(ctx: &Interactive<'_>, available: &BTreeSet<ProviderId>) -> bool {
    all_models().any(|m| chat::usable(&m, ctx.prices, available, ctx.selection, false).is_ok())
}

/// Every route to every model of the catalogue, the leads first.
fn all_models() -> impl Iterator<Item = ModelRef> {
    [Tier::Lead, Tier::Sidekick].into_iter().flat_map(tier)
}

pub(crate) fn tier(tier: Tier) -> impl Iterator<Item = ModelRef> {
    let rows = MODELS.iter().filter(move |m| m.tier == tier);
    rows.flat_map(|row| row.references())
        .map(|(provider, id)| ModelRef {
            provider,
            model: id.into(),
        })
}

/// Offer the model screen for the roles that nothing has chosen. `running` is what the
/// launch can start with as it is. Without it a launch needs an answer, and `None` then
/// means that the person gave none.
pub(crate) async fn ask_models(
    io: &mut impl Prompts,
    ctx: &Interactive<'_>,
    first: &First<'_>,
    running: Option<&Models>,
    available: &BTreeSet<ProviderId>,
    scanner: &Scanner,
) -> Result<Option<Settled>, u8> {
    let Ok(prices) = ctx.prices.as_ref() else {
        return Ok(None);
    };
    let (settings, paths) = (ctx.settings, &ctx.launch.paths);
    let choices = ModelChoices {
        session_sidekick: None,
        resuming: false,
        flags: ctx.flags,
        settings,
        env: &ctx.launch.env,
        available,
    };
    let safe = |text: &str| safe_line(text, scanner);
    let by = |source: &ModelSource| safe(&model_label(None, source, paths).1);
    let check = |m: &ModelRef| ctx.check_folder(m, available);
    let can_run = |m: &ModelRef| {
        chat::usable(m, ctx.prices, available, ctx.selection, false).map_err(|no| Unusable {
            why: safe(&no.why),
            ..no
        })
    };
    let mut notes: Vec<_> = plan_note(ctx.selection, available)
        .iter()
        .map(|note| safe(note))
        .collect();

    let set_lead = running.filter(|m| m.lead_source != ModelSource::Default);
    // In a chat that cannot delegate launch resolves no sidekick, and one can be set still.
    let chosen = choices.choose_role(AgentRole::Sidekick, Some(&check), &mut vec![]);
    let set_sidekick = match (ctx.sidekick_refusal, chosen) {
        (Some(why), _) => Some(Err(why.to_owned())),
        (None, Ok(choice)) if choice.source != ModelSource::Default => Some(Ok(choice)),
        (None, Ok(_) | Err(ModelError::NoPairing(_) | ModelError::NoSidekick { .. })) => None,
        (None, Err(e)) => Some(Err(e.to_string())),
    };
    if set_lead.is_some() && set_sidekick.is_some() {
        return Ok(None);
    }
    let named_sidekick = match &set_sidekick {
        Some(Ok(choice)) => choice.model.as_ref().map(|m| &m.model),
        _ => None,
    };
    let choose_critic = |lead: &ModelRef, skipped: &mut Vec<String>| {
        let sources = first.critic.choices(settings, None);
        choices.choose_critic(lead, sources, check, first.refused_alias, skipped)
    };
    let critic = |lead: &ModelRef| {
        let mut skipped = vec![];
        let chosen = choose_critic(lead, &mut skipped);
        let asks = "next, and at each launch";
        critic::beside(lead, chosen, &skipped, asks, paths, scanner)
    };
    let suggested = suggest(available, ctx.selection.plan_models(), prices);
    // The leads this launch could start with, the first to mark before the rest.
    let leads: Vec<_> = match set_lead {
        Some(models) => vec![models.lead.model.clone()],
        None => {
            let first = suggested.iter().map(|s| s.lead.clone());
            let first = first.chain(running.map(|m| m.lead.model.clone()));
            let all = first.chain(all_models());
            all.filter(|m| can_run(m).is_ok()).collect()
        }
    };
    let mut starts = leads
        .iter()
        .filter(|lead| critic(lead).refusal != Some(Refusal::Stops));
    // Beside its own critic a lead would have Fusor ask for another at each launch.
    let mut quiet = starts
        .clone()
        .filter(|lead| critic(lead).refusal.is_none() && tier(Tier::Lead).any(|m| m == **lead));
    // A model already set as the sidekick is not suggested for the lead as well, unless
    // nothing else can run.
    let other = |m: &&ModelRef| Some(*m) != named_sidekick;
    let marked = quiet.clone().find(other).or_else(|| quiet.next());
    let marked = marked.or_else(|| starts.clone().find(other));
    let Some(marked) = marked.or_else(|| starts.next()) else {
        // Whichever lead is picked, launch would stop on the critic, so it stops here.
        let Some(Err(refused)) = leads.first().map(|m| choose_critic(m, &mut vec![])) else {
            return Ok(None);
        };
        io.say(&format!("fusor: {}", refused.reason(paths, scanner)));
        return Err(exit::USAGE);
    };
    let lead = match set_lead {
        Some(models) => set(Some(marked), by(&models.lead_source)),
        None => FirstRole::Free(ModelChoice::Model(marked.clone())),
    };
    let sidekick_source = match &set_sidekick {
        Some(Ok(choice)) => choice.source.clone(),
        _ => {
            let mut files = settings.model_choices(AgentRole::Sidekick);
            let file = files.find(|s| s.scope.folder_file().is_none());
            let file = file.filter(|s| ctx.flags.1.is_none() || s.scope == Scope::Managed);
            file.map_or(ModelSource::Flag("--sidekick-model"), |s| {
                setting_source(&s)
            })
        }
    };
    // Launch stops on a critic that is set and cannot review for the lead it starts with.
    let stop = running.and_then(|m| {
        let refused = choose_critic(&m.lead.model, &mut vec![]).err()?;
        (!refused.replaceable()).then(|| refused.reason(paths, scanner))
    });
    let no_sidekick = ctx.no_sidekick(available);
    // The person's own sidekick that cannot run stays in the file, and leaves the role to
    // pick for this run.
    let repick = no_sidekick.is_some()
        && ctx.may_delegate
        && ctx.sidekick_refusal.is_none()
        && matches!(sidekick_source, ModelSource::File(Scope::FusorUser, _));
    let sidekick = match &set_sidekick {
        Some(_) if repick => {
            let why = no_sidekick.as_deref().unwrap_or_default();
            let why = why.trim_end_matches('.');
            let (why, until) = match named_sidekick.map(fusor_tui::model_name) {
                Some(name) => (
                    why.replacen(&name, &format!(", {name},"), 1),
                    format!("{name} can run or "),
                ),
                None => (format!(" cannot run: {why}"), String::new()),
            };
            notes.push(safe(&format!(
                "Your saved sidekick{why}. One picked here is for this run only. If you save \
                 a lead, new chats start with it alone until {until}you change sidekick.model."
            )));
            FirstRole::Free(ModelChoice::None)
        }
        Some(Ok(_)) => set(named_sidekick, by(&sidekick_source)),
        Some(Err(e)) => {
            let by = by(&sidekick_source);
            notes.push(safe(&format!("The sidekick from {by} cannot run: {e}")));
            FirstRole::Set {
                choice: ModelChoice::Open,
                by,
            }
        }
        None => FirstRole::Free(
            match (running.and_then(|m| m.sidekick.as_ref()), &suggested) {
                (Some(model), _) => ModelChoice::Model(model.clone()),
                (None, Some(s)) => {
                    let marked = ModelChoice::Model(marked.clone());
                    let model = s.sidekick.clone().map(ModelChoice::Model);
                    model.filter(|m| *m != marked).unwrap_or(ModelChoice::None)
                }
                // The plan's list could not be read, so there is nothing to go by.
                (None, None) => ModelChoice::Open,
            },
        ),
    };
    let set_effort = [settings.lead_effort(), settings.sidekick_effort()];
    let set_effort = set_effort.iter().flatten().next().map(setting_source);
    let effort_by = match (first.effort, set_effort) {
        (_, Some(source @ ModelSource::File(Scope::Managed, _))) => Some(source),
        (Some(_), _) => Some(ModelSource::Flag("--effort")),
        (None, source) => source,
    };
    let path = shown_path(&paths.fusor_dir.join("settings.json"), &paths.home);
    let models = FirstModels {
        lead,
        sidekick,
        critic: Box::new(critic),
        usable: Box::new(can_run),
        auto: Box::new(|lead| critic::alternatives(lead, &check).next()),
        efforts: Box::new(efforts(settings, first.level, first.effort, available)),
        effort_by: effort_by.as_ref().map(by),
        effort_left: None,
        prices,
        notes,
        alone: (!ctx.may_delegate).then(|| {
            let why = if first.no_delegate {
                "--no-delegate runs the lead alone here."
            } else {
                "This folder runs the lead alone."
            };
            format!("{why} A sidekick you save is for other chats.")
        }),
        keeps_sidekick: repick,
        file: path.clone(),
        starts: running.is_some() && stop.is_none(),
        setup: false,
    };
    let screen = FirstScreen::new(models).with_scanner(scanner);
    let (picks, save) = match io.pick_models(screen).await {
        FirstAnswer::Interrupt => return Err(exit::INTERRUPTED),
        FirstAnswer::Esc => {
            if let Some(reason) = stop {
                io.say(&format!("fusor: {reason}"));
                return Err(exit::USAGE);
            }
            if running.is_some() {
                io.say("No default saved. Fusor will ask again next time.");
            }
            return Ok(None);
        }
        FirstAnswer::Save(picks) => (picks, true),
        FirstAnswer::Once(picks) => (picks, false),
    };
    let mut said = Vec::new();
    let mut saved = false;
    if save {
        let mut kept = picks.clone();
        kept.sidekick.take_if(|_| repick);
        let outcome = save_picks(&paths.fusor_dir, &path, &kept);
        saved = outcome.is_ok();
        let line = shown_safely(&outcome.unwrap_or_else(|why| why));
        io.say(&line);
        said.push(line);
    } else {
        io.say("Using these models for this run. Nothing was saved, so Fusor will ask again next time.");
    }
    let sidekick = match &picks.sidekick {
        Some(ModelChoice::Model(model)) => Some(Some(model.clone())),
        // None beside a saved sidekick that cannot run is no pick: that one is used again when
        // it can run.
        Some(_) => (!repick).then_some(None),
        None => None,
    };
    let critic = picks.critic.as_ref().and_then(ModelChoice::typed);
    let effort = picks.effort;
    let answered = Answered {
        lead: picks.lead.clone(),
        sidekick,
        critic: critic.clone(),
        effort,
    };
    let Some(lead) = picks
        .lead
        .or_else(|| set_lead.map(|models| models.lead.model.clone()))
    else {
        return Ok(None);
    };
    let mut failure = None;
    let sidekick = match (picks.sidekick, &set_sidekick) {
        (Some(ModelChoice::Model(model)), _) => Some(model),
        (_, Some(_)) if no_sidekick.is_some() => {
            failure = no_sidekick.as_deref().map(safe);
            None
        }
        (None, Some(_)) => named_sidekick.cloned(),
        _ => None,
    };
    let answer = Pair { lead, sidekick };
    let (mut models, mut note) = answer.selected(ctx);
    if let Some(running) = running.filter(|m| m.lead.model == answer.lead) {
        models.lead = running.lead.clone();
    }
    // What the person did not choose here keeps the name of its source.
    if let Some(set) = set_lead {
        models.lead_source = set.lead_source.clone();
    }
    if let Some(Ok(choice)) = &set_sidekick
        && (!repick || models.sidekick.is_none())
    {
        models.sidekick_source = choice.source.clone();
        note = None;
    }
    if let Some(why) = failure.filter(|_| ctx.may_delegate) {
        models.without_scout(why);
        note = None;
    }
    // The session follows the file that Enter saved to, unless another one comes before it.
    let mut files = ctx.settings.model_choices(AgentRole::Sidekick);
    let follows = saved && !repick && !files.any(|s| s.scope != Scope::Flag);
    let picked_sidekick = answered.sidekick.clone().filter(|_| !follows);
    io.models().answer(ctx, answered);
    Ok(Some(Settled {
        models,
        note,
        said,
        critic,
        effort,
        picked_sidekick,
        answered: true,
    }))
}

/// What the lead and the sidekick of a new chat ask for. `lead` is an effort for the lead
/// alone, which only managed policy comes before.
pub(crate) fn efforts<'a>(
    settings: &'a MergedSettings,
    level: Option<LevelName>,
    lead: Option<Effort>,
    available: &'a BTreeSet<ProviderId>,
) -> impl Fn(&ModelRef, Option<&ModelRef>) -> (Effort, Option<Effort>) + 'a {
    let asked = with_flag(settings.lead_effort(), lead);
    let own = settings.sidekick_effort().map(|s| s.value);
    move |lead, sidekick| {
        let (profile, level) = run_profile(level, settings, lead, sidekick, available);
        let level = profile.level(level);
        (
            asked.unwrap_or(level.lead_effort),
            sidekick.map(|_| own.unwrap_or(level.sidekick_effort)),
        )
    }
}

impl Personal<'_> {
    /// `lead opus, sidekick none`, for a line about a save.
    pub fn named(&self) -> String {
        let parts = [
            ("lead", self.lead.map(ToString::to_string)),
            ("sidekick", self.sidekick.map(str::to_owned)),
            ("critic", self.critic.map(str::to_owned)),
            ("effort", self.pair_effort.map(|e| e.as_str().to_owned())),
        ];
        let parts = parts.into_iter();
        let parts = parts.filter_map(|(role, value)| Some(format!("{role} {}", value?)));
        parts.collect::<Vec<_>>().join(", ")
    }
}

/// Save what the person chose, and say what was saved or why nothing was.
fn save_picks(dir: &Path, path: &str, picks: &FirstPicks) -> Result<String, String> {
    let sidekick = picks.sidekick.as_ref().and_then(ModelChoice::typed);
    let critic = picks.critic.as_ref().and_then(ModelChoice::typed);
    let picks = Personal {
        lead: picks.lead.as_ref(),
        sidekick: sidekick.as_deref(),
        critic: critic.as_deref(),
        pair_effort: picks.effort,
    };
    let saved = write_unset(dir, &picks);
    let again = "Your picks are in use for this run, and Fusor will ask again next time.";
    match saved {
        Ok(()) => Ok(format!(
            "Saved to {path}: {}. /model changes them in a chat.",
            picks.named()
        )),
        Err(NotSaved::NotAnObject(_)) => Err(format!(
            "Not saved: {path} is not a JSON object. Fix it. {again}"
        )),
        Err(NotSaved::KeyNotAnObject(_, key)) => Err(format!(
            "Not saved: {key} in {path} is not an object. Fix or remove it. {again}"
        )),
        Err(NotSaved::Taken(_, key)) => Err(format!(
            "Not saved: {path} already sets {key}, and the screen did not show that value. {again}"
        )),
        Err(NotSaved::Io(_, e)) if e.kind() == io::ErrorKind::TimedOut => {
            Err(format!("Not saved: {e}. {again}"))
        }
        Err(NotSaved::Io(_, e) | NotSaved::Record(_, e)) => {
            Err(format!("Not saved: {path}: {e}. {again}"))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use fusor_protocol::{Effort, ModelRef, ProviderId};
    use fusor_provider::pairing::default_pairing;
    use serde_json::{Value, json};
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::{NotSaved, Personal, write_personal, write_unset};

    fn write_pairing(dir: &Path, lead: &ModelRef, sidekick: &ModelRef) -> Result<(), NotSaved> {
        let sidekick = sidekick.to_string();
        let pair = Personal {
            lead: Some(lead),
            sidekick: Some(&sidekick),
            ..Personal::default()
        };
        write_personal(dir, &pair)
    }

    #[test]
    fn a_switch_changes_only_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let read = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
        super::switch_extension(dir.path(), "review:links", false).unwrap();
        assert_eq!(read(), json!({"skills":{"review:links":{"enabled":false}}}));
        fs::write(
            &file,
            r#"{"lead":{"model":"x"},"skills":{"a":{"note":1,"enabled":false}}}"#,
        )
        .unwrap();
        super::switch_extension(dir.path(), "a", true).unwrap();
        assert_eq!(
            read(),
            json!({"lead":{"model":"x"},"skills":{"a":{"note":1,"enabled":true}}})
        );
        for text in [r#"{"skills":[]}"#, r#"{"skills":{"a":false}}"#, "[]"] {
            fs::write(&file, text).unwrap();
            assert!(super::switch_extension(dir.path(), "a", false).is_err());
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
    }

    #[test]
    fn a_busy_settings_directory_times_out_and_preserves_the_file() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        let file = home.join("settings.json");
        let original = r#"{"maxBudgetUsd":0}"#;
        fs::write(&file, original).unwrap();
        let lock = fs::File::open(&home).unwrap();
        lock.lock_shared().unwrap();
        let (done, finished) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
            let start = Instant::now();
            let result = write_pairing(&home, &pair.lead, &pair.sidekick);
            let _ = done.send((start.elapsed(), result));
        });
        // Release the lock even if the writer regresses to an unbounded wait.
        let result = finished.recv_timeout(Duration::from_secs(8));
        drop(lock);
        writer.join().unwrap();
        let (elapsed, result) = result.expect("the writer must time out");
        assert!(elapsed >= Duration::from_secs(5));
        let Err(NotSaved::Io(path, e)) = result else {
            panic!("expected a busy error, got {result:?}");
        };
        assert_eq!(path, dir.path());
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        let message = e.to_string();
        assert!(
            message.contains("waited 5 seconds for the lock on"),
            "{message}"
        );
        assert!(
            message.contains(&dir.path().display().to_string()),
            "{message}"
        );
        assert!(!message.contains("remove"), "{message}");
        assert_eq!(fs::read_to_string(file).unwrap(), original);
    }

    #[test]
    fn another_settings_writer_waits_for_the_same_directory_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        let lock = fs::File::open(&home).unwrap();
        lock.lock().unwrap();
        let (ready, start) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
            ready.send(()).unwrap();
            write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
            done.send(()).unwrap();
        });
        start.recv().unwrap();
        assert_eq!(
            finished.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"maxBudgetUsd":0}"#).unwrap();
        drop(lock);
        writer.join().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(saved["maxBudgetUsd"], 0);
        assert!(saved["lead"]["model"].is_string());
    }

    #[test]
    fn a_new_settings_file_is_0600_and_an_existing_one_keeps_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        for mode in [0o644, 0o664] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, mode);
        }
    }

    #[test]
    fn the_writer_makes_the_directory_0700() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".fusor");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
        assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn the_writer_leaves_a_file_that_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        for text in ["[]", "{not json"] {
            fs::write(&file, text).unwrap();
            let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
            assert!(matches!(error, NotSaved::NotAnObject(_)));
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn a_failed_write_leaves_the_old_settings_whole() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        let original = r#"{"lead":{"other":true},"other":10}"#;
        fs::write(&file, original).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        // Occupy write_whole's temporary name with a directory, even when run as root.
        fs::create_dir(
            dir.path()
                .join(format!(".settings.json.{}", std::process::id())),
        )
        .unwrap();
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::Io(..)));
        assert_eq!(fs::read(&file).unwrap(), original.as_bytes());
    }

    // A link that names nothing yet is replaced by a new file, as `fusor setup` has
    // always done: the write goes beside the link and is renamed over it. The file the
    // link named is not made.
    #[test]
    fn a_dangling_link_is_replaced_by_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".fusor");
        fs::create_dir(&home).unwrap();
        let target = dir.path().join("nowhere/settings.json");
        let file = home.join("settings.json");
        std::os::unix::fs::symlink(&target, &file).unwrap();
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
        let meta = fs::symlink_metadata(&file).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert!(!target.exists());
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["lead"]["model"], pair.lead.to_string());
        assert_eq!(saved["sidekick"]["model"], pair.sidekick.to_string());
    }

    // A `lead` or `sidekick` that is there and is not an object is the person's own
    // text, and is not replaced.
    #[test]
    fn the_writer_leaves_a_file_whose_lead_or_sidekick_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        for text in [
            r#"{"lead":"opus","sidekick":["haiku"]}"#,
            r#"{"lead":{"model":"opus"},"sidekick":42}"#,
            r#"{"lead":null}"#,
        ] {
            fs::write(&file, text).unwrap();
            let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
            assert!(matches!(error, NotSaved::KeyNotAnObject(..)), "{text}");
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::KeyNotAnObject(_, "lead")));
        fs::write(&file, r#"{"sidekick":[]}"#).unwrap();
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::KeyNotAnObject(_, "sidekick")));
    }

    // A role the caller does not change keeps its stored text, an alias included, and
    // whatever else is under it. Its shape is not looked at either.
    #[test]
    fn a_role_that_is_not_written_is_left_as_stored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        let sidekick = pair.sidekick.to_string();
        let sidekick = Personal {
            sidekick: Some(&sidekick),
            ..Personal::default()
        };
        fs::write(&file, r#"{"lead":{"model":"opus","x":1},"b":2}"#).unwrap();
        write_personal(dir.path(), &sidekick).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({
                "lead": {"model": "opus", "x": 1},
                "b": 2,
                "sidekick": {"model": pair.sidekick.to_string()},
            })
        );
        // The file's own order of keys is kept.
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.find("\"lead\"").unwrap() < text.find("\"b\"").unwrap());
        assert!(text.find("\"b\"").unwrap() < text.find("\"sidekick\"").unwrap());
        fs::write(&file, r#"{"lead":"opus"}"#).unwrap();
        write_personal(dir.path(), &sidekick).unwrap();
        let lead = Personal {
            lead: Some(&pair.lead),
            ..Personal::default()
        };
        write_personal(dir.path(), &lead).unwrap_err();
    }

    #[test]
    fn a_critic_is_saved_beside_its_personal_limits_and_left_alone_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"critic":{"rounds":2},"b":1}"#).unwrap();
        let read = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
        for choice in ["auto", "none", "openai:gpt-6.3-astra"] {
            let critic = Personal {
                critic: Some(choice),
                ..Personal::default()
            };
            write_personal(dir.path(), &critic).unwrap();
            let expected = serde_json::json!({"critic":{"rounds":2,"model":choice},"b":1});
            assert_eq!(read(), expected);
            write_personal(dir.path(), &Personal::default()).unwrap();
            assert_eq!(read(), expected);
        }
    }

    #[test]
    fn the_writer_saves_none_and_pair_effort_and_leaves_omitted_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let original = r#"{"lead":{"model":"opus"},"sidekick":{"model":"luna","x":1},"effortLevel":"max","b":2}"#;
        fs::write(&file, original).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let read = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
        let none = Personal {
            sidekick: Some("none"),
            ..Personal::default()
        };
        write_personal(dir.path(), &none).unwrap();
        let mut expected = json!({"lead":{"model":"opus"},"sidekick":{"model":"none","x":1},"effortLevel":"max","b":2});
        assert_eq!(read(), expected);
        for (effort, name) in [(Effort::High, "high"), (Effort::XHigh, "xhigh")] {
            let effort = Personal {
                pair_effort: Some(effort),
                ..Personal::default()
            };
            write_personal(dir.path(), &effort).unwrap();
            expected["pairEffort"] = json!(name);
            assert_eq!(read(), expected);
        }
        // Another choice, and no choice at all, leave the saved effort alone.
        write_personal(dir.path(), &none).unwrap();
        write_personal(dir.path(), &Personal::default()).unwrap();
        assert_eq!(read(), expected);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let choices = Personal {
            sidekick: Some("none"),
            pair_effort: Some(fusor_protocol::Effort::Low),
            ..Personal::default()
        };
        // Neither a sidekick that is the person's own text nor a file that cannot be
        // replaced loses anything, and the effort is not saved without the sidekick.
        for (original, blocked) in [(r#"{"sidekick":"luna"}"#, false), (r#"{"b":2}"#, true)] {
            fs::write(&file, original).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            if blocked {
                let staged = format!(".settings.json.{}", std::process::id());
                fs::create_dir(dir.path().join(staged)).unwrap();
            }
            write_personal(dir.path(), &choices).unwrap_err();
            assert_eq!(fs::read(&file).unwrap(), original.as_bytes());
        }
    }

    #[test]
    fn the_writer_keeps_other_keys_and_writes_through_a_link() {
        let dir = tempfile::TempDir::new().unwrap();
        let shared = dir.path().join("shared.json");
        fs::write(
            &shared,
            r#"{"output": {"capChars": 1234}, "lead":{"other":true}}"#,
        )
        .unwrap();
        let home = dir.path().join("fusor");
        fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&shared, home.join("settings.json")).unwrap();
        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".to_owned(),
        };
        let sidekick = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".to_owned(),
        };
        write_pairing(&home, &lead, &sidekick).unwrap();
        assert!(
            fs::symlink_metadata(home.join("settings.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let text = fs::read_to_string(&shared).unwrap();
        assert!(text.contains("anthropic:claude-opus-5-5"), "{text}");
        assert!(text.contains("capChars"), "{text}");
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(saved["output"]["capChars"], 1234);
        assert_eq!(saved["lead"]["other"], true);
        assert_eq!(saved["sidekick"]["model"], "openai:gpt-6-luna");
    }

    #[test]
    fn the_writer_replaces_the_file_whole_and_leaves_no_temporary_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"output": {"capChars": 1234}}"#).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&file).unwrap().ino();
        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".to_owned(),
        };
        let sidekick = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".to_owned(),
        };
        write_pairing(dir.path(), &lead, &sidekick).unwrap();
        // A new file was renamed into place, so a failed write could not have truncated
        // the old one; it keeps the old file's mode and other keys.
        let meta = fs::metadata(&file).unwrap();
        assert_ne!(meta.ino(), before);
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        let doc: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(doc["output"]["capChars"], 1234);
        assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5");
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    use std::collections::{BTreeMap, VecDeque};
    use std::path::{Path, PathBuf};

    use fusor_config::{ConfigPaths, MergedSettings, StdFs, TrustState, load_settings};
    use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
    use fusor_provider::pricing::PriceTable;
    use fusor_tui::ask::{Answer, Ask, Question, Step};
    use fusor_tui::{FirstAnswer, FirstScreen};

    use crate::headless::{CriticArgs, key_var};
    use crate::held::Held;
    use crate::launch::keys_and_scanner;
    use crate::launch_plan::{First, Interactive, Prompts, Settled, plan, with_defaults};
    use crate::setup::KeyOutcome;

    const SETTINGS: &str = ".fusor/settings.json";
    const CLAUDE: &str = ".claude/settings.json";
    const OPUS: &str = "anthropic:claude-opus-5-5";
    const HAIKU: &str = "anthropic:claude-haiku-5-5";
    const LUNA: &str = "openai:gpt-6-luna";
    const FABLE: &str = "anthropic:claude-fable-5-2";

    /// The screen as it opens in a window of 100 columns, and its answer to these keys:
    /// `v` and `^` move, `>` is Tab, `u` moves right, a space picks, `!` is Enter and `x` is Esc. `c` is
    /// Ctrl+C.
    pub(crate) fn pressed(mut screen: FirstScreen<'_>, keys: &str) -> (String, FirstAnswer) {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let shown = |screen: &FirstScreen<'_>| {
            let lines = screen.lines(100, 40, false);
            let lines = lines.iter().map(|l| l.to_string().trim_end().to_owned());
            lines.collect::<Vec<_>>().join("\n")
        };
        let opened = shown(&screen);
        for key in keys.chars() {
            let code = match key {
                'v' => KeyCode::Down,
                '^' => KeyCode::Up,
                '>' => KeyCode::Tab,
                'u' => KeyCode::Right,
                '!' => KeyCode::Enter,
                'x' => KeyCode::Esc,
                'c' => return (opened, screen.answer(Answer::Interrupt)),
                other => KeyCode::Char(other),
            };
            if let Step::Done(answer) = screen.on_key(KeyEvent::new(code, KeyModifiers::NONE)) {
                return (opened, screen.answer(answer));
            }
        }
        panic!("no answer from {keys:?}: {}", shown(&screen));
    }

    #[derive(Default)]
    struct Script {
        keys: VecDeque<&'static str>,
        screens: Vec<String>,
        answers: VecDeque<Answer>,
        questions: Vec<Question>,
        lines: Vec<String>,
        models: Held,
        edit: Option<PathBuf>,
        /// Questions asked since the terminal was last told to echo.
        hidden: usize,
    }

    impl Prompts for Script {
        async fn pick_models(&mut self, models: FirstScreen<'_>) -> FirstAnswer {
            if let Some(file) = self.edit.take() {
                fs::write(
                    file,
                    r#"{"launchBanner":"static","lead":{"model":"haiku"}}"#,
                )
                .unwrap();
            }
            let keys = self.keys.pop_front().expect("unexpected screen");
            let (screen, answer) = pressed(models, keys);
            self.screens.push(screen);
            answer
        }

        async fn question(&mut self, question: Question) -> Answer {
            self.questions.push(question);
            self.hidden += 1;
            self.answers.pop_front().expect("unexpected question")
        }

        fn show_typing(&mut self) {
            self.hidden = 0;
        }

        fn models(&self) -> &Held {
            &self.models
        }

        async fn keys(
            &mut self,
            _: &Path,
            _: &MergedSettings,
            _: crate::setup::KeyStep,
        ) -> Result<KeyOutcome, u8> {
            panic!("unexpected key step")
        }

        fn say(&mut self, line: &str) {
            self.lines.push(line.to_owned());
        }
    }

    struct Chat {
        home: tempfile::TempDir,
        launch: crate::Launch,
        io: Script,
        prices: Result<PriceTable, String>,
        flags: (Option<&'static str>, Option<&'static str>),
        recorded: Option<ModelRef>,
        recorded_sidekick: Option<&'static str>,
        delegate: bool,
        first_chat: bool,
        draws: bool,
        selection: crate::access::Selection,
        critic: CriticArgs,
        effort: Option<Effort>,
    }

    impl Chat {
        fn new(keys: &[ProviderId]) -> Self {
            let home = tempfile::tempdir().unwrap();
            let mut env = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
            for &key in keys {
                env.insert(key_var(key).0.into(), format!("{key}-test-key"));
            }
            let fs = StdFs::new(&env);
            let repo = home.path().join("repo");
            fs::create_dir(&repo).unwrap();
            let mut paths = ConfigPaths::from_env(&env, &repo, &fs);
            paths.managed_dir = None;
            Self {
                home,
                prices: crate::stats::prices(&paths.fusor_dir),
                launch: crate::Launch { env, paths, fs },
                io: Script::default(),
                flags: (None, None),
                recorded: None,
                recorded_sidekick: None,
                delegate: true,
                first_chat: true,
                draws: true,
                selection: crate::access::tests::scripted(
                    crate::access::Snapshot::missing(),
                    keys.contains(&OpenAi),
                    &[],
                ),
                critic: CriticArgs::default(),
                effort: None,
            }
        }

        fn file(&self, name: &str, contents: Value) {
            let file = self.home.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents.to_string()).unwrap();
        }

        fn saved(&self) -> Value {
            serde_json::from_slice(&fs::read(self.home.path().join(SETTINGS)).unwrap()).unwrap()
        }

        async fn run(
            &mut self,
            keys: impl IntoIterator<Item = &'static str>,
        ) -> Result<Settled, u8> {
            let launch = &self.launch;
            let mut access = keys_and_scanner(launch);
            let (settings, _) = load_settings(&launch.paths, &launch.fs, TrustState::Trusted, None);
            let selection = &self.selection;
            let ctx = Interactive {
                selection,
                launch,
                settings: &settings,
                flags: self.flags,
                prices: &self.prices,
                may_delegate: self.delegate,
                sidekick_refusal: None,
                scout_only: false,
                recorded: self.recorded.as_ref(),
                recorded_sidekick: self
                    .recorded_sidekick
                    .map(|name| self.io.models.own_sidekick(name)),
                draws: self.draws,
            };
            self.io.keys = keys.into_iter().collect();
            let settled = with_defaults(
                &mut self.io,
                ctx,
                &mut access,
                |ctx, keys| {
                    plan(
                        ctx,
                        &selection.available(keys),
                        &mut crate::headless::Skipped::default(),
                        |p| {
                            keys.get(p)
                                .map(|_| ())
                                .ok_or_else(|| format!("missing {p}"))
                        },
                    )
                    .map_err(|_| 2)
                },
                First {
                    chat: self.first_chat,
                    critic: &self.critic,
                    refused_alias: &|_| None,
                    effort: self.effort,
                    level: None,
                    no_delegate: false,
                },
            )
            .await;
            // Every question turns echo off, and none here leads to a key prompt.
            assert_eq!(self.io.hidden, 0, "echo was left off");
            let settled = settled?;
            assert!(self.io.keys.is_empty(), "expected another screen");
            assert!(self.io.answers.is_empty(), "expected another question");
            Ok(settled)
        }
    }

    const TERRA: &str = "openai:gpt-6.1-terra";
    const ASTRA: &str = "openai:gpt-6.3-astra";

    fn on_plan(keys: &[ProviderId], listed: &[&str]) -> Chat {
        use crate::access::tests::{scripted, signed_in};
        let mut chat = Chat::new(keys);
        chat.selection = scripted(signed_in(), keys.contains(&OpenAi), listed);
        chat
    }

    /// The lead and the sidekick a chat starts with.
    fn pair(settled: &Settled) -> (String, Option<String>) {
        let models = &settled.models;
        let sidekick = models.sidekick.as_ref().map(ToString::to_string);
        (models.lead.model.to_string(), sidekick)
    }

    fn named(lead: &str, sidekick: impl Into<Option<&'static str>>) -> (String, Option<String>) {
        (lead.into(), sidekick.into().map(str::to_owned))
    }

    const AGAIN: &str = "No default saved. Fusor will ask again next time.";

    #[tokio::test]
    async fn first_run_with_an_openai_key_offers_astra_and_terra_and_enter_saves_both() {
        for mut chat in [
            Chat::new(&[OpenAi]),
            on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]),
        ] {
            let plan = chat.selection.uses_plan(OpenAi);
            let settled = chat.run(["!"]).await.unwrap();
            assert_eq!(pair(&settled), named(ASTRA, TERRA));
            assert!(settled.note.is_none() && settled.critic.is_none());
            assert_eq!(
                chat.saved(),
                json!({"lead":{"model":ASTRA},"sidekick":{"model":TERRA}})
            );
            let screen = &chat.io.screens[0];
            let payer = if plan { "ChatGPT plan" } else { "API key" };
            let sent = format!(
                "Sends code to OpenAI, your {payer}: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra"
            );
            assert!(screen.contains(&sent), "{screen}");
            assert!(screen.contains("❯✓ GPT-6.3 Astra  $8/$40"), "{screen}");
            assert!(screen.ends_with("Esc quit"), "{screen}");
            let line = "Saved to ~/.fusor/settings.json: lead openai:gpt-6.3-astra, sidekick openai:gpt-6.1-terra. /model changes them in a chat.";
            assert_eq!(chat.io.lines, [line]);
            assert_eq!(settled.said, [line]);
            // Both are saved, so nothing is asked again.
            chat.io = Script::default();
            assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, TERRA));
        }
    }

    #[tokio::test]
    async fn first_run_on_a_plan_dims_what_the_plan_lacks() {
        // A spare OpenAI key changes nothing.
        let mut chat = on_plan(&[Anthropic, OpenAi], &["gpt-6.3-astra", "gpt-6.1-terra"]);
        let settled = chat.run(["x"]).await.unwrap();
        assert_eq!(settled.models.lead.model.to_string(), OPUS);
        assert!(settled.models.scout_failure.is_some());
        let screen = &chat.io.screens[0];
        assert!(screen.contains("GPT-6 Luna     not on plan"), "{screen}");
        assert!(screen.contains("GPT-6.2 Sol    not on plan"), "{screen}");
        assert!(screen.contains("✓ GPT-6.1 Terra  $1/$5"), "{screen}");
        assert!(
            screen.contains("Your ChatGPT plan does not list GPT-6 Luna."),
            "{screen}"
        );
        assert!(
            screen.contains(
                "Sends code to Anthropic, your API key: lead Opus 5.5\n\
                 Sends code to OpenAI, your ChatGPT plan: sidekick GPT-6.1 Terra"
            ),
            "{screen}"
        );
        assert!(!chat.home.path().join(SETTINGS).exists());
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, TERRA));
        assert!(settled.models.scout_failure.is_none());
    }

    #[tokio::test]
    async fn a_router_key_alone_offers_the_routed_pair_and_names_the_route() {
        let mut chat = Chat::new(&[OpenRouter]);
        chat.run(["!"]).await.unwrap();
        let screen = chat.io.screens[0].replace('\n', " ");
        for sent in [
            "Sends code to Anthropic through OpenRouter, your API key: lead Opus 5.5",
            "Sends code to OpenAI through OpenRouter, your API key: sidekick GPT-6 Luna",
        ] {
            assert!(screen.contains(sent), "{screen}");
        }
        assert_eq!(
            chat.saved(),
            json!({
                "lead":{"model":"openrouter:anthropic/claude-opus-5.5"},
                "sidekick":{"model":"openrouter:openai/gpt-6-luna"}
            })
        );
    }

    #[tokio::test]
    async fn a_plan_with_neither_sidekick_asks_and_suggests_the_lead_alone() {
        let mut chat = on_plan(&[Anthropic, OpenAi], &["gpt-6.3-astra"]);
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, None));
        assert!(settled.models.scout_failure.is_none());
        let screen = &chat.io.screens[0];
        assert!(
            screen.contains("Your ChatGPT plan does not list GPT-6 Luna."),
            "{screen}"
        );
        assert!(
            screen.contains(
                "No sidekick: the lead works alone.\n\
                 Enter saves None, so new chats start without a sidekick."
            ),
            "{screen}"
        );
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":"none"}})
        );
    }

    /// The lead's own source does not hide why it has no sidekick.
    #[tokio::test]
    async fn a_lead_that_a_flag_names_still_says_why_it_works_alone() {
        for listed in [&["gpt-6.3-astra"][..], &["gpt-6.3-astra", "gpt-6.1-terra"]] {
            for flag in [true, false] {
                let mut chat = on_plan(&[Anthropic], listed);
                if flag {
                    chat.flags.0 = Some(FABLE);
                } else {
                    chat.file("repo/.fusor/settings.json", json!({"lead":{"model":FABLE}}));
                }
                let settled = chat.run([]).await.unwrap();
                assert_eq!(pair(&settled), named(FABLE, None));
                assert_eq!(
                    chat.io.lines,
                    ["Your ChatGPT plan does not list GPT-6 Luna. Fable 5.2 works alone."]
                );
                // Not on a later chat, nor about a sidekick the person turned off.
                chat.io.lines.clear();
                chat.first_chat = false;
                chat.run([]).await.unwrap();
                chat.first_chat = true;
                chat.file(SETTINGS, json!({"sidekick":{"model":"none"}}));
                chat.run([]).await.unwrap();
                assert!(chat.io.lines.is_empty(), "{:?}", chat.io.lines);
            }
        }
    }

    #[tokio::test]
    async fn a_failed_plan_list_enables_no_plan_row() {
        use crate::access::tests::{failed, signed_in};
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.selection = failed(signed_in(), true);
        chat.delegate = false;
        // Enter needs a sidekick first. Terra and Luna take no pick, and Haiku does.
        let settled = chat.run(["!>v vv ^ !"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, None));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":HAIKU}})
        );
        let screen = &chat.io.screens[0];
        for name in [
            "GPT-6.3 Astra",
            "GPT-6.2 Sol  ",
            "GPT-6.1 Terra",
            "GPT-6 Luna   ",
        ] {
            assert!(screen.contains(&format!("{name}  unavailable")), "{screen}");
        }
        assert!(
            screen.contains("Could not check the ChatGPT plan model list."),
            "{screen}"
        );

        // Where the lead can delegate it starts alone, as an unattended run does.
        chat.file(SETTINGS, json!({}));
        chat.io = Script::default();
        chat.delegate = true;
        let settled = chat.run([]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, None));
        let line = &chat.io.lines[0];
        assert!(line.starts_with("Could not check the ChatGPT plan model list."));
        assert!(line.ends_with(" Opus 5.5 works alone."), "{line}");
        assert_eq!(chat.saved(), json!({}));
    }

    #[tokio::test]
    async fn none_and_an_effort_chosen_on_first_run_are_saved() {
        let mut chat = Chat::new(&[OpenAi]);
        // No sidekick, no critic, and one stop up from medium.
        let settled = chat.run([">vvv > >u !"]).await.unwrap();
        assert_eq!(pair(&settled), named(ASTRA, None));
        let saved = chat.saved();
        assert_eq!(saved["sidekick"], json!({"model":"none"}));
        assert_eq!(saved["critic"], json!({"model":"none"}));
        assert_eq!(saved["pairEffort"], "high");
        assert_eq!(settled.critic.as_deref(), Some("none"));
        assert_eq!(settled.effort, Some(Effort::High));
    }

    #[tokio::test]
    async fn an_untouched_scale_saves_no_effort() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        let settled = chat.run([">>>!"]).await.unwrap();
        assert_eq!(settled.effort, None);
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":LUNA}})
        );
    }

    #[tokio::test]
    async fn s_uses_the_picks_and_saves_nothing() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        // Fable, no sidekick, and Astra as the critic.
        let settled = chat.run(["^^ >v >vvv s"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, None));
        assert_eq!(settled.critic.as_deref(), Some(ASTRA));
        assert!(settled.note.is_some() && settled.said.is_empty());
        assert_eq!(settled.picked_sidekick, Some(None));
        assert!(!chat.home.path().join(SETTINGS).exists());
        assert_eq!(
            chat.io.lines,
            [
                "Using these models for this run. Nothing was saved, so Fusor will ask again next time."
            ]
        );
        // A later chat of this run keeps all of it.
        chat.first_chat = false;
        let settled = chat.run([]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, None));
        assert_eq!(settled.critic.as_deref(), Some(ASTRA));
        assert_eq!(settled.picked_sidekick, Some(None));
        // The next run asks again.
        chat.io = Script::default();
        chat.first_chat = true;
        assert_eq!(pair(&chat.run(["x"]).await.unwrap()), named(OPUS, LUNA));
    }

    #[tokio::test]
    async fn esc_starts_a_working_launch_and_quits_one_that_needs_a_choice() {
        let mut chat = Chat::new(&[Anthropic]);
        let settled = chat.run(["x"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, HAIKU));
        assert!(chat.io.screens[0].ends_with("Esc start"));
        assert_eq!(chat.io.lines, [AGAIN]);

        let mut chat = Chat::new(&[OpenAi]);
        assert_eq!(chat.run(["x"]).await.err(), Some(crate::exit::USAGE));
        assert!(chat.io.screens[0].ends_with("Esc quit"));
        assert!(!chat.home.path().join(SETTINGS).exists());

        for keys in [&[Anthropic][..], &[OpenAi]] {
            let mut chat = Chat::new(keys);
            assert_eq!(chat.run(["c"]).await.err(), Some(crate::exit::INTERRUPTED));
            assert!(!chat.home.path().join(SETTINGS).exists());
        }
    }

    /// The chat that Esc would start runs into the critic, so Esc quits and says why.
    #[tokio::test]
    async fn esc_quits_when_a_critic_that_is_set_would_stop_the_chat() {
        for managed in [false, true] {
            let mut chat = Chat::new(&[Anthropic]);
            if managed {
                chat.launch.paths.managed_dir = Some(chat.home.path().join("managed"));
                chat.file(
                    "managed/managed-settings.json",
                    json!({"critic":{"model":"opus"}}),
                );
            } else {
                chat.critic.critic_model = Some("opus".into());
            }
            assert_eq!(chat.run(["x"]).await.err(), Some(crate::exit::USAGE));
            let screen = &chat.io.screens[0];
            assert!(screen.ends_with("Esc quit"), "{screen}");
            let [line] = &chat.io.lines[..] else {
                panic!("{:?}", chat.io.lines);
            };
            assert!(line.starts_with("fusor: Critic from "), "{line}");
            assert!(
                line.ends_with(": Opus 5.5 must be different from the lead."),
                "{line}"
            );
            assert!(!chat.home.path().join(SETTINGS).exists());
            // Another lead starts beside it.
            let settled = chat.run(["!"]).await.unwrap();
            assert_eq!(pair(&settled), named(FABLE, HAIKU));
        }
        // One from the personal file only asks, so Esc starts.
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"critic":{"model":"opus"}}));
        assert_eq!(pair(&chat.run(["x"]).await.unwrap()), named(OPUS, HAIKU));
        assert!(chat.io.screens[0].ends_with("Esc start"));
        assert_eq!(chat.io.lines, [AGAIN]);
    }

    /// Saved together, a lead and a critic that are one model ask at each launch.
    #[tokio::test]
    async fn a_lead_that_is_not_the_saved_critic_is_marked_where_one_can_run() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"critic":{"model":"opus"}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, HAIKU));
        let screen = chat.io.screens[0].replace('\n', " ");
        assert!(!screen.contains("Fusor asks"), "{screen}");

        // A saved lead leaves nothing else to mark.
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(
            SETTINGS,
            json!({"lead":{"model":"opus"},"critic":{"model":"opus"}}),
        );
        chat.run(["!"]).await.unwrap();
        let screen = chat.io.screens[0].replace('\n', " ");
        assert!(screen.contains(CLASH), "{screen}");
    }

    const CLASH: &str = "Fusor asks for another one next, and at each launch until \
                         critic.model or the lead changes.";

    #[tokio::test]
    async fn a_pair_can_be_saved_where_this_folder_cannot_delegate() {
        for keys in [&[Anthropic, OpenAi][..], &[OpenAi]] {
            let mut chat = Chat::new(keys);
            chat.delegate = false;
            let settled = chat.run(["!"]).await.unwrap();
            let (lead, sidekick) = if keys.len() == 2 {
                (OPUS, LUNA)
            } else {
                (ASTRA, TERRA)
            };
            assert_eq!(pair(&settled), named(lead, None));
            assert_eq!(
                chat.saved(),
                json!({"lead":{"model":lead},"sidekick":{"model":sidekick}})
            );
            let screen = &chat.io.screens[0];
            assert!(
                screen.contains(
                    "This folder runs the lead alone. A sidekick you save is for other chats."
                ),
                "{screen}"
            );
        }
    }

    #[tokio::test]
    async fn without_a_terminal_nothing_is_asked_or_saved() {
        // A terminal that cannot draw the screen (TERM unset, empty or `dumb`).
        let mut chat = Chat::new(&[Anthropic]);
        chat.draws = false;
        assert_eq!(pair(&chat.run([]).await.unwrap()), named(OPUS, HAIKU));
        assert!(chat.io.lines.is_empty());
        assert!(!chat.home.path().join(SETTINGS).exists());
        let mut chat = Chat::new(&[OpenAi]);
        chat.draws = false;
        assert_eq!(chat.run([]).await.err(), Some(crate::exit::USAGE));
        assert!(
            chat.io.lines[0].starts_with("fusor: "),
            "{:?}",
            chat.io.lines
        );
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_named_model_or_a_resume_is_not_asked() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.flags.0 = Some(OPUS);
        chat.run([]).await.unwrap();
        chat.flags = (None, Some(HAIKU));
        chat.run([]).await.unwrap();
        chat.flags = (None, None);
        chat.recorded = Some(default_pairing(&[Anthropic].into()).unwrap().lead);
        chat.run([]).await.unwrap();
        chat.recorded = None;
        chat.first_chat = false;
        chat.run([]).await.unwrap();
        assert!(chat.io.lines.is_empty());
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_folders_model_is_honoured_and_not_asked_about() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file("repo/.fusor/settings.json", json!({"lead":{"model":"astra"},"sidekick":{"model":HAIKU},"permissions":{"allow":["Bash(*)"]}}));
        chat.file("repo/.claude/settings.json", json!({"model":LUNA}));
        assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, HAIKU));
        chat.file(
            "repo/.fusor/settings.json",
            json!({"lead":{"model":"astra"}}),
        );
        assert_eq!(
            chat.run([]).await.unwrap().models.lead.model.to_string(),
            ASTRA
        );
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_saved_role_shows_as_fixed_and_only_the_other_is_saved() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"lead":{"model":FABLE}}));
        // The cursor opens on the sidekick, and nothing in the lead column takes a pick.
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, HAIKU));
        assert!(chat.io.screens[0].contains("❯✓ Haiku 5.5"));
        assert!(chat.io.screens[0].contains("✓ Fable 5.2"));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":FABLE},"sidekick":{"model":HAIKU}})
        );
        chat.io = Script::default();
        chat.run([]).await.unwrap();

        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":HAIKU}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, HAIKU));
        assert!(chat.io.lines[0].contains(": lead anthropic:claude-opus-5-5. /model"));

        // With OpenAI alone the lead has to be picked, and a saved sidekick stays.
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":"luna"}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(ASTRA, LUNA));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":ASTRA},"sidekick":{"model":"luna"}})
        );
    }

    #[tokio::test]
    async fn a_saved_sidekick_that_cannot_run_is_shown_with_its_reason() {
        let mut chat = on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]);
        chat.file(SETTINGS, json!({"sidekick":{"model":LUNA}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(ASTRA, None));
        let screen = chat.io.screens[0].replace('\n', " ");
        let why = "Your saved sidekick, GPT-6 Luna, is absent from your plan. One picked here is \
                   for this run only. If you save a lead, new chats start with it alone until \
                   GPT-6 Luna can run or you change sidekick.model.";
        assert!(screen.contains(why), "{screen}");
        // Enter saves no None here, and Luna is the session's sidekick once it can run.
        assert!(!screen.contains("Enter saves None"), "{screen}");
        assert_eq!(settled.picked_sidekick, None);
        assert!(settled.models.scout_failure.is_some());
        assert_eq!(chat.saved()["sidekick"], json!({"model":LUNA}));
    }

    #[tokio::test]
    async fn either_spelling_of_a_saved_fusor_lead_completes_the_personal_pair() {
        for mut settings in [json!({"model":"astra"}), json!({"lead":{"model":"astra"}})] {
            let mut chat = Chat::new(&[Anthropic, OpenAi]);
            settings["sidekick"] = json!({"model":LUNA});
            chat.file(SETTINGS, settings.clone());
            chat.file(
                "repo/.claude/settings.local.json",
                json!({"model":"sonnet"}),
            );
            assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, LUNA));
            assert_eq!(chat.saved(), settings);
        }
    }

    #[tokio::test]
    async fn a_model_in_the_claude_settings_file_is_not_a_default() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(CLAUDE, json!({"model":"fable"}));
        chat.run(["!"]).await.unwrap();
        assert!(chat.io.screens[0].contains("❯✓ Opus 5.5"));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":LUNA}})
        );
        assert_eq!(
            fs::read_to_string(chat.home.path().join(CLAUDE)).unwrap(),
            r#"{"model":"fable"}"#
        );
    }

    #[tokio::test]
    async fn a_critic_or_an_effort_that_is_set_already_is_shown_and_not_saved() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.critic.critic_model = Some("auto".into());
        chat.effort = Some(Effort::High);
        chat.run(["!"]).await.unwrap();
        let screen = chat.io.screens[0].replace('\n', " ");
        assert!(screen.contains("✓ Auto (GPT-6.3 Astra)"), "{screen}");
        assert!(screen.contains("Lead high · Sidekick medium"), "{screen}");
        assert!(
            screen.contains("sidekick GPT-6 Luna, critic GPT-6.3 Astra"),
            "{screen}"
        );
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":LUNA}})
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_written_keeps_the_picks_for_this_run_and_says_so() {
        const KEPT: &str =
            "Your picks are in use for this run, and Fusor will ask again next time.";
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!([]));
        let settled = chat.run([">^ !"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, HAIKU));
        assert_eq!(chat.saved(), json!([]));
        assert_eq!(
            chat.io.lines,
            [format!(
                "Not saved: ~/.fusor/settings.json is not a JSON object. Fix it. {KEPT}"
            )]
        );
        assert_eq!(settled.said, chat.io.lines);

        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.launch.paths.fusor_dir = chat.home.path().join("my\nsettings");
        fs::create_dir_all(chat.launch.paths.fusor_dir.join("settings.json")).unwrap();
        let settled = chat.run([">^ >> v!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, HAIKU));
        let line = &settled.said[0];
        assert!(line.starts_with("Not saved: ~/my?settings/settings.json: "));
        assert!(line.ends_with(KEPT), "{line}");
        // A later chat of this run still has every pick.
        chat.first_chat = false;
        let later = chat.run([]).await.unwrap();
        assert_eq!(
            (later.critic, later.effort),
            (settled.critic, settled.effort)
        );

        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        let original = r#"{"lead":"opus","sidekick":["haiku"]}"#;
        fs::create_dir_all(chat.home.path().join(".fusor")).unwrap();
        fs::write(chat.home.path().join(SETTINGS), original).unwrap();
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, LUNA));
        assert_eq!(
            fs::read_to_string(chat.home.path().join(SETTINGS)).unwrap(),
            original
        );
        assert!(
            settled.said[0].starts_with(
                "Not saved: lead in ~/.fusor/settings.json is not an object. Fix or remove it."
            ),
            "{:?}",
            settled.said
        );
    }

    /// The file gained a lead while the screen was up, and the screen never showed it.
    #[tokio::test]
    async fn a_value_the_screen_did_not_show_is_not_replaced() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.io.edit = Some(chat.home.path().join(SETTINGS));
        fs::create_dir_all(chat.home.path().join(".fusor")).unwrap();
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, LUNA));
        assert_eq!(
            chat.saved(),
            json!({"launchBanner":"static","lead":{"model":"haiku"}})
        );
        assert!(
            settled.said[0].starts_with(
                "Not saved: ~/.fusor/settings.json already sets lead, and the screen did not show"
            ),
            "{:?}",
            settled.said
        );
        // Nor does the file hold the sidekick.
        assert_eq!(settled.picked_sidekick, Some(settled.models.sidekick));
    }

    #[test]
    fn the_first_write_fills_only_what_is_unset() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[Anthropic].into()).unwrap();
        let sidekick = pair.sidekick.to_string();
        let choices = Personal {
            lead: Some(&pair.lead),
            sidekick: Some(&sidekick),
            critic: Some("none"),
            pair_effort: Some(Effort::High),
        };
        for text in [
            r#"{"model":"fable"}"#,
            r#"{"lead":{"model":"fable"}}"#,
            r#"{"sidekick":{"model":"none"}}"#,
            r#"{"critic":{"model":"auto"}}"#,
            r#"{"effortLevel":"low"}"#,
            r#"{"pairEffort":"low"}"#,
            r#"{"pairEffort":"hgih","effortLevel":"low"}"#,
        ] {
            fs::write(&file, text).unwrap();
            let error = write_unset(dir.path(), &choices).unwrap_err();
            assert!(matches!(error, NotSaved::Taken(..)), "{text}: {error:?}");
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
        fs::write(&file, r#"{"critic":{"rounds":2},"b":1}"#).unwrap();
        write_unset(dir.path(), &choices).unwrap();
        // The same again is no change, so it is no conflict.
        write_unset(dir.path(), &choices).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["critic"], json!({"rounds":2,"model":"none"}));
        assert_eq!(saved["pairEffort"], "high");
    }

    /// Settings read none of these as a choice, so the screen shows the role or the effort as
    /// unset, and the picks have to be savable.
    #[tokio::test]
    async fn a_value_that_settings_read_as_unset_does_not_block_the_save() {
        for text in [
            json!({"pairEffort":"hgih"}),
            json!({"effortLevel":"hgih"}),
            json!({"pairEffort":5}),
            // `lead.model` is read before `model`.
            json!({"model":"fable","lead":{"model":"default"}}),
            json!({"lead":{"model":5}}),
        ] {
            let mut chat = Chat::new(&[OpenAi]);
            chat.file(SETTINGS, text.clone());
            let settled = chat.run([">>>u !"]).await.unwrap();
            assert!(
                settled.said[0].starts_with("Saved to"),
                "{text}: {:?}",
                settled.said
            );
            let saved = chat.saved();
            assert_eq!(saved["lead"]["model"], ASTRA, "{text}");
            assert_eq!(saved["pairEffort"], "high", "{text}");
            chat.io = Script::default();
            assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, TERRA));
        }
    }

    /// `s` holds for the run. A session resumed in it keeps what it chose for itself.
    #[tokio::test]
    async fn picks_for_one_run_leave_a_resumed_sessions_own_sidekick() {
        let mut chat = Chat::new(&[Anthropic]);
        // Fable, no sidekick, Opus as the critic and high.
        let settled = chat.run(["^^ >vv >v >u s"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, None));
        let picked = (settled.critic, settled.effort);
        assert!(picked.0.is_some());
        assert_eq!(picked.1, Some(Effort::High));
        chat.first_chat = false;
        for own in [None, Some(HAIKU), Some("none"), Some(LUNA)] {
            chat.flags.0 = Some(OPUS);
            chat.recorded = Some(default_pairing(&[Anthropic].into()).unwrap().lead);
            chat.recorded_sidekick = own;
            // Luna has no key, so this asks. The first row is Opus with Haiku.
            let asks = own == Some(LUNA);
            chat.io.answers.extend(asks.then_some(Answer::Row(0)));
            let settled = chat.run([]).await.unwrap();
            let sidekick = own.filter(|name| *name != "none").map(|_| HAIKU);
            assert_eq!(pair(&settled), named(OPUS, sidekick), "{own:?}");
            assert_eq!((settled.critic, settled.effort), (None, None), "{own:?}");
            assert_eq!(settled.picked_sidekick, None, "{own:?}");
            assert_eq!(chat.io.questions.len(), usize::from(asks));
            // /clear starts a session with no choice of its own.
            chat.flags.0 = None;
            chat.recorded = None;
            chat.recorded_sidekick = None;
            let settled = chat.run([]).await.unwrap();
            assert_eq!(pair(&settled), named(FABLE, None), "{own:?}");
            assert_eq!((settled.critic, settled.effort), picked, "{own:?}");
            assert_eq!(settled.picked_sidekick, Some(None), "{own:?}");
        }
        assert_eq!(chat.io.screens.len(), 1);
    }

    #[tokio::test]
    async fn a_model_without_a_price_or_a_key_cannot_be_picked() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.delegate = false;
        let models = &mut chat.prices.as_mut().unwrap().models;
        models.remove("claude-haiku-5-5");
        chat.run(["x"]).await.unwrap();
        let screen = &chat.io.screens[0];
        assert!(screen.contains("Haiku 5.5      no price"), "{screen}");
        assert!(screen.contains("GPT-6 Luna     no key"), "{screen}");
        // No pair starts with OpenAI alone, so a lead saved for it works alone unasked.
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"lead":{"model":LUNA}}));
        chat.run([]).await.unwrap();
    }

    /// The screen would only ask about the same launch twice.
    #[tokio::test]
    async fn a_replacement_chosen_for_this_run_is_not_followed_by_the_screen() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"lead":{"model":LUNA}}));
        chat.io.answers = [Answer::Row(0)].into();
        let settled = chat.run([]).await.unwrap();
        assert_eq!(settled.models.lead.model.to_string(), OPUS);
        assert_eq!(chat.saved(), json!({"lead":{"model":LUNA}}));
    }

    #[tokio::test]
    async fn one_model_is_never_marked_for_both_roles() {
        for delegate in [true, false] {
            let mut chat = on_plan(&[Anthropic], &["gpt-6.1-terra"]);
            chat.file(SETTINGS, json!({"lead":{"model":TERRA}}));
            chat.delegate = delegate;
            let settled = chat.run(["!"]).await.unwrap();
            assert_eq!(settled.models.lead.model.to_string(), TERRA);
            assert_ne!(chat.saved()["sidekick"]["model"], TERRA);
        }
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":ASTRA}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named("openai:gpt-6.2-sol", ASTRA));
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"sidekick":{"model":OPUS}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, OPUS));
    }

    /// Luna is no lead-tier model, and a plan that lists nothing else still runs it.
    #[tokio::test]
    async fn a_plan_with_luna_alone_can_start_with_it() {
        let mut chat = on_plan(&[], &["gpt-6-luna"]);
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(LUNA, None));
        assert!(chat.io.screens[0].contains("❯✓ GPT-6 Luna"));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":LUNA},"sidekick":{"model":"none"}})
        );
    }

    /// Launch passes over a folder's critic that is the lead, so the lead stays free.
    #[tokio::test]
    async fn a_folders_critic_does_not_take_the_lead_away() {
        let repo = "repo/.fusor/settings.json";
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(repo, json!({"critic":{"model":"opus"}}));
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(OPUS, LUNA));
        let screen = &chat.io.screens[0];
        assert!(screen.contains("❯✓ Opus 5.5"), "{screen}");
        assert!(!screen.contains(", critic"), "{screen}");
        assert!(
            screen.contains("Critic not used: Opus 5.5 from .fusor/settings.json must be"),
            "{screen}"
        );
        // Beside another lead it is the critic, and nothing of it is saved.
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(repo, json!({"critic":{"model":"opus"}}));
        let settled = chat.run(["^^ !"]).await.unwrap();
        assert_eq!(pair(&settled), named(FABLE, LUNA));
        assert_eq!(settled.critic, None);
        assert!(chat.saved().get("critic").is_none());

        // The person's own critic is next in line, as it is for launch.
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(repo, json!({"critic":{"model":"opus"}}));
        chat.file(SETTINGS, json!({"critic":{"model":"astra"}}));
        chat.run(["!"]).await.unwrap();
        let screen = &chat.io.screens[0];
        assert!(screen.contains("critic GPT-6.3 Astra"), "{screen}");
    }

    #[tokio::test]
    async fn a_critic_that_is_the_only_lead_of_the_plan_leaves_the_screen_to_answer() {
        for (file, said) in [
            (
                "repo/.fusor/settings.json",
                "Critic not used: GPT-6.3 Astra from",
            ),
            (SETTINGS, CLASH),
        ] {
            let mut chat = on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]);
            chat.file(file, json!({"critic":{"model":"astra"}}));
            let settled = chat.run(["!"]).await.unwrap();
            assert_eq!(pair(&settled), named(ASTRA, TERRA));
            let screen = &chat.io.screens[0].replace('\n', " ");
            assert!(screen.contains(said), "{screen}");
            assert!(!screen.contains(", critic"), "{screen}");
        }
    }

    /// A critic that launch would stop on leaves the other models, or stops here unsaved.
    #[tokio::test]
    async fn a_critic_that_stops_the_launch_stops_it_before_the_screen() {
        let mut chat = on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]);
        chat.critic.critic_model = Some("astra".into());
        let settled = chat.run(["!"]).await.unwrap();
        assert_eq!(pair(&settled), named(TERRA, None));

        for (critic, why) in [
            ("fable", "Critic from --critic-model: Fable 5.2 "),
            ("nonsense", "Critic from --critic-model: "),
        ] {
            let mut chat = Chat::new(&[OpenAi]);
            chat.critic.critic_model = Some(critic.into());
            assert_eq!(chat.run([]).await.err(), Some(crate::exit::USAGE));
            assert_eq!(chat.io.lines.len(), 1);
            let line = &chat.io.lines[0];
            assert!(line.starts_with(&format!("fusor: {why}")), "{line}");
            assert!(!chat.home.path().join(SETTINGS).exists());
        }
        // A lead that is fixed leaves nothing else to pick.
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"lead":{"model":OPUS}}));
        chat.critic.critic_model = Some("opus".into());
        assert_eq!(chat.run([]).await.err(), Some(crate::exit::USAGE));
        // The person's own is replaced by an answer, and the screen says so.
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"critic":{"model":"fable"}}));
        chat.run(["!"]).await.unwrap();
        let screen = chat.io.screens[0].replace('\n', " ");
        assert!(!screen.contains("Not used"), "{screen}");
        assert!(
            screen.contains("Critic from ~/.fusor/settings.json: Fable 5.2 "),
            "{screen}"
        );
        assert!(
            screen.contains(
                "Fusor asks for another one next, and at each launch until it can run or \
                 critic.model changes."
            ),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn the_only_model_that_runs_can_lead_though_it_is_the_sidekick_too() {
        for file in [SETTINGS, "repo/.fusor/settings.json"] {
            for delegate in [true, false] {
                let mut chat = on_plan(&[], &["gpt-6-luna"]);
                chat.delegate = delegate;
                chat.file(file, json!({"sidekick":{"model":"luna"}}));
                let settled = chat.run(["!"]).await.unwrap();
                let sidekick = delegate.then_some(LUNA);
                assert_eq!(pair(&settled), named(LUNA, sidekick));
                let screen = &chat.io.screens[0];
                assert!(screen.contains("❯✓ GPT-6 Luna"), "{screen}");
                assert_eq!(chat.saved()["lead"], json!({"model":LUNA}));
            }
        }
    }

    /// Neither name is a model, so the screen shows the role as open and Enter fills it.
    #[tokio::test]
    async fn a_saved_default_is_replaced_by_the_first_pick() {
        for old in ["default", "opusplan"] {
            for lead in [json!({"lead":{"model":old}}), json!({"model":old})] {
                let mut chat = Chat::new(&[OpenAi]);
                let mut settings = lead;
                settings["sidekick"] = json!({"model":old});
                chat.file(SETTINGS, settings);
                let settled = chat.run(["!"]).await.unwrap();
                assert_eq!(pair(&settled), named(ASTRA, TERRA));
                assert!(
                    settled.said[0].starts_with("Saved to"),
                    "{:?}",
                    settled.said
                );
                assert_eq!(chat.saved()["lead"], json!({"model":ASTRA}));
                assert_eq!(chat.saved()["sidekick"], json!({"model":TERRA}));
                // It is not asked again.
                chat.io = Script::default();
                assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, TERRA));
            }
        }
    }

    /// The file keeps the person's sidekick, and the chat can still start with another.
    #[tokio::test]
    async fn a_saved_sidekick_that_cannot_run_leaves_the_role_to_pick_for_this_run() {
        for sidekick in [HAIKU, "nonsense"] {
            for key in ["!", "s"] {
                let mut chat = Chat::new(&[OpenAi]);
                chat.file(SETTINGS, json!({"sidekick":{"model":sidekick}}));
                // Up from None to Luna and Terra, past Haiku.
                let keys = if key == "!" { ">^^^ !" } else { ">^^^ s" };
                let settled = chat.run([keys]).await.unwrap();
                assert_eq!(pair(&settled), named(ASTRA, TERRA));
                assert_eq!(
                    settled.picked_sidekick,
                    Some(settled.models.sidekick.clone())
                );
                assert!(settled.models.scout_failure.is_none());
                let screen = chat.io.screens[0].replace('\n', " ");
                let why = if sidekick == HAIKU {
                    "Your saved sidekick, Haiku 5.5, cannot run because no Anthropic API key was \
                     found. One picked here is for this run only."
                } else {
                    "Your saved sidekick cannot run: "
                };
                assert!(screen.contains(why), "{screen}");
                assert_eq!(chat.saved()["sidekick"], json!({"model":sidekick}));
                assert_eq!(chat.saved().get("lead").is_some(), key == "!");
                // A later chat of this run keeps it.
                chat.first_chat = false;
                assert_eq!(pair(&chat.run([]).await.unwrap()), named(ASTRA, TERRA));
            }
        }
    }
}
