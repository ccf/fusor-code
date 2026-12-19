//! One-time settings import. The only long-lived inputs are the personal
//! Fusor file and the set of sources still to check. A new checkout never
//! joins that set, even on its second launch.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use fusor_config::{
    ConfigPaths, MODEL_ALIASES, MergedSettings, ReadFs, Scope, TrustState,
    load_settings_with_personal, read_imports,
};
use fusor_protocol::{AgentRole, ModelRef, ProviderId};
use fusor_secrets::Scanner;
use fusor_store::SessionStore;
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{model_name, shown_safely};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::defaults::{NotSaved, is_claude_path, update_settings};
use crate::headless::{ModelChoices, ModelSource, ResolvedModel, RunArgs, parse_budget};
use crate::launch_plan::{Interactive, Prompts, shown_path};
use crate::{Launch, credentials, exit};

const STATE: &str = "settings-import.json";
const FOLDER: [&str; 4] = [
    "model",
    "effortLevel",
    "autoCompactEnabled",
    "autoCompactWindow",
];

/// Store outstanding keys, not a global "done" bit. Keep the identity of an
/// imported personal lead so it does not mask a second folder's old lead.
/// An explicitly chosen personal lead outranked every Claude model.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Pending {
    personal: BTreeSet<String>,
    folders: BTreeMap<PathBuf, BTreeSet<String>>,
    imported_lead: Option<String>,
    defaults_chosen: bool,
}

#[derive(PartialEq)]
enum History {
    New,
    Upgrading,
    Saved,
}

impl Pending {
    fn read(launch: &Launch) -> Result<(Self, History), String> {
        let home = &launch.paths.fusor_dir;
        let file = home.join(STATE);
        let error = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
        match launch.fs.read(&file) {
            Ok(bytes) => {
                return Ok((
                    serde_json::from_slice(&bytes).map_err(|e| error(&e))?,
                    History::Saved,
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(error(&e)),
        }
        // Snapshot only roots. Inspect a folder's settings when it is next
        // used and trusted, never while visiting another repository.
        let mut folders = BTreeMap::new();
        let mut history = History::New;
        if home.join("sessions").is_dir() {
            let store = SessionStore::open(home).map_err(|e| e.to_string())?;
            let list = store.sessions().map_err(|e| e.to_string())?;
            for (id, meta) in list.sessions {
                if meta.parent.is_some() {
                    continue;
                }
                history = History::Upgrading;
                if !folders.contains_key(&meta.project_root)
                    && fusor_tui::resume::folder_files_notice(&store, &id, true).is_none()
                {
                    folders
                        .entry(meta.project_root)
                        .or_insert_with(|| FOLDER.map(String::from).into());
                }
            }
        }
        let personal = FOLDER
            .into_iter()
            .chain(["maxBudgetUsd"])
            .chain(MODEL_ALIASES.map(|(alias, _)| alias))
            .map(String::from)
            .collect();
        Ok((
            Self {
                personal,
                folders,
                imported_lead: None,
                defaults_chosen: false,
            },
            history,
        ))
    }

    fn save(&self, paths: &ConfigPaths) -> Result<(), NotSaved> {
        let file = paths.fusor_dir.join(STATE);
        let failed = |e| NotSaved::Io(file.clone(), e);
        if is_claude_path(&file, &paths.claude_dir) {
            return Err(failed(io::Error::other(
                "refusing to write to Claude Code's files",
            )));
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.fusor_dir)
            .map_err(failed)?;
        let bytes = serde_json::to_vec(self).map_err(|e| failed(e.into()))?;
        credentials::write_whole(&file, &bytes, 0o600).map_err(failed)
    }
}

struct Change {
    source: Scope,
    key: String,
    original: Value,
    target: String,
    value: Value,
}

impl Change {
    fn file(&self, paths: &ConfigPaths) -> String {
        if let Some(file) = self.source.folder_file() {
            return file.to_owned();
        }
        let dir = if self.source == Scope::User {
            &paths.claude_dir
        } else {
            &paths.fusor_dir
        };
        shown_path(&dir.join("settings.json"), &paths.home)
    }

    fn destination(&self, paths: &ConfigPaths) -> String {
        if self.source.is_repo() {
            format!(
                "importedFolders[{}].{}",
                paths.project_root.display(),
                self.target
            )
        } else {
            self.target.clone()
        }
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

pub(crate) fn budget(value: &Value) -> Result<rust_decimal::Decimal, String> {
    parse_budget(&text(value)).map_err(|e| format!("invalid maxBudgetUsd setting: {e}"))
}

fn full(m: &ResolvedModel) -> String {
    format!("{}{}", m.model, if m.one_m { "[1m]" } else { "" })
}

/// Use the settings bytes that passed the launch's trust check for each
/// trial, even when the account or the person's answer takes time.
pub(crate) struct Import<'a> {
    pub launch: &'a Launch,
    pub fs: &'a dyn ReadFs,
    pub scanner: &'a Scanner,
    pub trust: TrustState,
    pub args: Option<&'a RunArgs>,
    pub resuming: bool,
}

impl Import<'_> {
    fn merged(&self, doc: Map<String, Value>) -> MergedSettings {
        load_settings_with_personal(
            &self.launch.paths,
            self.fs,
            self.trust,
            self.args.and_then(|a| a.settings.as_deref()),
            doc,
        )
    }

    pub fn propose(
        &self,
        settings: &MergedSettings,
        available: &BTreeSet<ProviderId>,
        ask: bool,
        check: impl Fn(&ModelRef) -> Result<(), String>,
    ) -> Result<Proposal, String> {
        let (pending, history) = Pending::read(self.launch)?;
        let paths = &self.launch.paths;
        let root = &paths.project_root;
        let folder = self.trust == TrustState::Trusted && pending.folders.contains_key(root);
        let review = self.args.is_none() || (ask && history == History::New);
        let mut proposal = Proposal {
            paths: paths.clone(),
            before: pending.clone(),
            initial: history != History::Saved,
            settings: settings.clone(),
            changes: vec![],
            deferred: vec![],
            lead: None,
            unavailable: None,
            review,
            solo: false,
            pending,
            original: Value::Null,
        };
        let pending = &mut proposal.pending;
        if self.args.is_some() && pending.personal.is_empty() && !folder {
            return Ok(proposal);
        }
        let doc = self
            .fs
            .read(&paths.fusor_dir.join("settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
            .unwrap_or_default();
        proposal.original = Value::Object(doc.clone());
        let own = &proposal.original;
        let imports = read_imports(
            paths,
            self.fs,
            if folder {
                TrustState::Trusted
            } else {
                TrustState::Untrusted
            },
        );
        let original = |source: Scope, key: &str| imports.get(&source)?.get(key);
        let temporary = |pointer: &str| {
            settings
                .sources
                .get(pointer)
                .is_some_and(|(s, _)| matches!(s, Scope::Managed | Scope::Flag))
        };
        let mut aliases = settings.clone();
        let scanner = self.scanner;
        for (alias, var) in MODEL_ALIASES {
            if !pending.personal.remove(alias) || own["modelAliases"].get(alias).is_some() {
                continue;
            }
            let Some((source, value)) = [Scope::FusorUser, Scope::User]
                .into_iter()
                .find_map(|s| Some((s, original(s, "env")?.get(var)?.as_str()?)))
            else {
                continue;
            };
            if temporary(&format!("/modelAliases/{alias}")) {
                pending.personal.insert(alias.into());
                continue;
            }
            if !scanner.redact(value).hits.is_empty() {
                continue;
            }
            if !aliases.value["modelAliases"].is_object() {
                aliases.value["modelAliases"] = json!({});
            }
            aliases.value["modelAliases"][alias] = json!(value);
            proposal.changes.push(Change {
                source,
                key: format!("env.{var}"),
                original: json!(value),
                target: format!("modelAliases.{alias}"),
                value: json!(value),
            });
        }
        let models = ModelChoices {
            settings: &aliases,
            available,
            flags: (None, None),
            resuming: false,
            env: &self.launch.env,
        };
        let personal_lead = own.pointer("/lead/model").or_else(|| own.get("model"));
        let explicit_lead =
            personal_lead.is_some_and(|v| v.as_str() != pending.imported_lead.as_deref());
        let imported = root
            .to_str()
            .and_then(|r| own.get("importedFolders")?.get(r));
        let flags = self.args;
        for key in FOLDER.into_iter().chain(["maxBudgetUsd"]) {
            let pointer = format!("/{key}");
            let masked = match key {
                "model" => {
                    self.resuming
                        || flags.is_some_and(|f| f.model.is_some())
                        || settings
                            .lead_choice()
                            .is_some_and(|s| matches!(s.scope, Scope::Managed | Scope::Flag))
                        || (settings.folder_model_file().is_some()
                            && models
                                .choose_role(AgentRole::Lead, Some(&check), &mut Vec::new())
                                .is_ok_and(|role| role.source.folder().is_some()))
                }
                "effortLevel" => {
                    flags.is_some_and(|f| f.effort.is_some())
                        || settings
                            .lead_effort()
                            .is_some_and(|s| s.scope != Scope::FusorUser)
                }
                "maxBudgetUsd" => {
                    flags.is_some_and(|f| f.max_budget_usd.is_some()) || temporary(&pointer)
                }
                _ => temporary(&pointer) || settings.folder_file(&pointer).is_some(),
            };
            let personal = pending.personal.remove(key)
                && !has(own, key)
                && original(Scope::User, key).is_some();
            let local = folder
                && pending
                    .folders
                    .get_mut(root)
                    .is_some_and(|keys| keys.remove(key))
                && !imported.is_some_and(|v| has(v, key))
                && !(key == "model" && explicit_lead)
                && [Scope::Local, Scope::Project]
                    .iter()
                    .any(|s| original(*s, key).is_some());
            if masked {
                if personal {
                    pending.personal.insert(key.into());
                }
                if local {
                    pending.folders.get_mut(root).unwrap().insert(key.into());
                }
                continue;
            }
            let target = match key {
                "model" => "lead.model",
                "effortLevel" if review => "pairEffort",
                _ => key,
            };
            // Try the folder first, so an unusable personal fallback cannot
            // break a working folder. Also save the personal choice for elsewhere.
            let mut folder_won = false;
            for source in [Scope::Local, Scope::Project, Scope::User] {
                if (source.is_repo() && (!local || folder_won)) || (!source.is_repo() && !personal)
                {
                    continue;
                }
                let Some(original) = original(source, key) else {
                    continue;
                };
                let mut change = Change {
                    source,
                    key: key.into(),
                    original: original.clone(),
                    target: target.into(),
                    value: original.clone(),
                };
                match key {
                    "model" => {
                        let name = original.as_str().expect("read_imports returns model names");
                        let resolved = models.resolve(
                            AgentRole::Lead,
                            Some(name),
                            ModelSource::File(
                                source,
                                source.folder_file().map_or_else(
                                    || paths.claude_dir.join("settings.json"),
                                    |file| root.join(file),
                                ),
                            ),
                        );
                        let resolved = match resolved {
                            Ok(choice) => choice.model.expect("a lead cannot be disabled"),
                            Err(_) if source.is_repo() => continue,
                            Err(_) if folder_won => {
                                pending.personal.insert(key.into());
                                continue;
                            }
                            Err(e) if review => {
                                let file = change.file(paths);
                                let reason = format!("model {name} from {file} cannot run: {e}");
                                proposal.unavailable =
                                    Some(shown_safely(&scanner.redact(&reason).text));
                                continue;
                            }
                            Err(e) => return Err(scanner.redact(&e.to_string()).text),
                        };
                        if source.is_repo() && check(&resolved.model).is_err() {
                            continue;
                        }
                        let id = full(&resolved);
                        if !scanner.redact(&id).hits.is_empty() {
                            return Err("a model setting contains a secret".into());
                        }
                        change.value = json!(id);
                        folder_won |= source.is_repo();
                        // Apply a policy/--settings alias on this run only.
                        if model_alias(name)
                            .is_some_and(|alias| temporary(&format!("/modelAliases/{alias}")))
                        {
                            if source.is_repo() {
                                pending.folders.get_mut(root).unwrap().insert(key.into());
                            } else {
                                pending.personal.insert(key.into());
                            }
                            proposal.deferred.push(change);
                            continue;
                        }
                        if !source.is_repo() {
                            if !review {
                                pending.imported_lead = Some(id);
                            }
                            proposal.lead = Some(resolved);
                        }
                    }
                    "maxBudgetUsd" => {
                        budget(original)?;
                    }
                    _ => {}
                }
                folder_won |= source.is_repo();
                proposal.changes.push(change);
            }
        }
        pending.defaults_chosen |= proposal.changes.iter().any(|c| c.target == "lead.model")
            || (review && !proposal.changes.is_empty());
        pending.folders.retain(|_, keys| !keys.is_empty());
        if !proposal.changes.is_empty() || !proposal.deferred.is_empty() {
            proposal.settings = self.merged(proposal.apply(doc, false)?);
        }
        Ok(proposal)
    }
}

fn has(file: &Value, key: &str) -> bool {
    match key {
        "model" => file.pointer("/lead/model").is_some() || file.get("model").is_some(),
        "effortLevel" => file.get("pairEffort").is_some() || file.get("effortLevel").is_some(),
        _ => file.get(key).is_some(),
    }
}

fn model_alias(name: &str) -> Option<&'static str> {
    let name = name.strip_prefix("anthropic:").unwrap_or(name);
    let name = name.split('[').next()?;
    fusor_provider::catalogue::MODELS
        .iter()
        .find(|m| m.override_var.is_some() && m.aliases.contains(&name))?
        .aliases
        .first()
        .copied()
}

pub(crate) struct Proposal {
    paths: ConfigPaths,
    pending: Pending,
    before: Pending,
    initial: bool,
    changes: Vec<Change>,
    deferred: Vec<Change>,
    original: Value,
    lead: Option<ResolvedModel>,
    unavailable: Option<String>,
    settings: MergedSettings,
    review: bool,
    solo: bool,
}

impl Proposal {
    pub fn personal(
        launch: &Launch,
        settings: &MergedSettings,
        available: &BTreeSet<ProviderId>,
    ) -> Result<Self, String> {
        let (_, scanner) = crate::launch::keys_and_scanner(launch);
        Import {
            launch,
            fs: &launch.fs,
            scanner: &scanner,
            trust: TrustState::Untrusted,
            args: None,
            resuming: false,
        }
        .propose(settings, available, true, |_| Ok(()))
    }

    pub fn settings(&self) -> &MergedSettings {
        &self.settings
    }
    pub fn lead(&self) -> Option<&ModelRef> {
        Some(&self.lead.as_ref()?.model)
    }
    pub fn effort(&self) -> Option<&str> {
        self.changes
            .iter()
            .find(|c| c.target == "pairEffort")?
            .value
            .as_str()
    }
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.unavailable.is_none()
    }
    pub fn solo(&mut self) {
        self.solo = true;
    }
    pub fn skip_defaults(&self) -> bool {
        self.pending.defaults_chosen || !self.is_empty() || !self.deferred.is_empty()
    }
    pub fn asks(&self) -> bool {
        self.review && !self.is_empty()
    }

    fn file(&self) -> String {
        shown_path(
            &self.paths.fusor_dir.join("settings.json"),
            &self.paths.home,
        )
    }

    pub fn preview(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut last = None;
        for change in &self.changes {
            let file = change.file(&self.paths);
            if last.as_ref() != Some(&file) {
                lines.push(format!("From {file}    Save in {}", self.file()));
                last = Some(file);
            }
            lines.push(shown_safely(&format!(
                "{}  {}  →  {}  {}",
                change.key,
                text(&change.original),
                change.target,
                text(&change.value)
            )));
        }
        lines.extend(self.unavailable.clone());
        lines
    }

    // Apply exactly the same leaves to a trial file and at save time. The
    // real write checks the latest file again before merging into it.
    fn apply(
        &self,
        mut doc: Map<String, Value>,
        saving: bool,
    ) -> Result<Map<String, Value>, String> {
        for change in self
            .changes
            .iter()
            .chain(self.deferred.iter().filter(|_| !saving))
        {
            let mut dest = &mut doc;
            let mut before = &self.original;
            if change.source.is_repo() {
                let root = self
                    .paths
                    .project_root
                    .to_str()
                    .ok_or("the repository path is not UTF-8")?;
                for part in ["importedFolders", root] {
                    dest = child(dest, part, saving)?;
                    before = &before[part];
                }
            }
            // Either spelling of a role or effort counts as an edit.
            let alternative = match change.target.as_str() {
                "lead.model" => Some("model"),
                "effortLevel" => Some("pairEffort"),
                "pairEffort" => Some("effortLevel"),
                _ => None,
            };
            let changed = alternative.is_some_and(|k| dest.get(k) != before.get(k));
            let mut key = change.target.as_str();
            if let Some((part, leaf)) = key.split_once('.') {
                dest = child(dest, part, saving)?;
                before = &before[part];
                key = leaf;
            }
            if saving && (changed || dest.get(key) != before.get(key)) {
                return Err(format!("{} changed during launch", change.target));
            }
            dest.insert(key.into(), change.value.clone());
        }
        Ok(doc)
    }

    fn commit(&self) -> Result<(), NotSaved> {
        if !self.changes.is_empty() {
            update_settings(
                &self.paths.fusor_dir,
                &self.paths.claude_dir,
                |doc, file| {
                    if !self.review
                        && file.starts_with(&self.paths.project_root)
                        && self.paths.project_root.join(".git").exists()
                    {
                        return Err(NotSaved::Io(
                            file.into(),
                            io::Error::other(
                                "the personal settings file points into this checkout",
                            ),
                        ));
                    }
                    for key in ["lead", "sidekick", "modelAliases"] {
                        if doc.get(key).is_some_and(|v| !v.is_object())
                            && self.changes.iter().any(|c| {
                                !c.source.is_repo()
                                    && c.target.split_once('.').is_some_and(|(k, _)| k == key)
                            })
                        {
                            return Err(NotSaved::KeyNotAnObject(file.into(), key));
                        }
                    }
                    *doc = self
                        .apply(std::mem::take(doc), true)
                        .map_err(|e| NotSaved::Io(file.into(), io::Error::other(e)))?;
                    Ok(())
                },
            )?;
        }
        if self.initial || self.before != self.pending {
            self.pending.save(&self.paths)?;
        }
        Ok(())
    }

    /// Confirm the reviewed roles and scale independently. An omitted role
    /// leaves its existing spelling and all other fields alone.
    pub fn save(
        mut self,
        lead: Option<&ModelRef>,
        sidekick: Option<&ModelRef>,
        effort: Option<&str>,
    ) -> Result<(), NotSaved> {
        self.select(lead, sidekick, effort);
        self.commit()
    }

    fn select(
        &mut self,
        lead: Option<&ModelRef>,
        sidekick: Option<&ModelRef>,
        effort: Option<&str>,
    ) {
        self.changes
            .retain(|c| !matches!(c.target.as_str(), "lead.model" | "pairEffort"));
        let lead = lead.map(|m| {
            self.lead
                .as_ref()
                .filter(|r| r.model == *m)
                .map_or_else(|| m.to_string(), full)
        });
        let sidekick = if self.solo {
            Some("none".into())
        } else {
            sidekick.map(ToString::to_string)
        };
        for (key, value) in [
            ("lead.model", lead),
            ("sidekick.model", sidekick),
            ("pairEffort", effort.map(String::from)),
        ] {
            if let Some(v) = value {
                self.changes.push(Change {
                    source: Scope::FusorUser,
                    key: key.into(),
                    original: Value::Null,
                    target: key.into(),
                    value: json!(v),
                });
            }
        }
    }

    pub fn upgrade(&self, scanner: &Scanner) -> Vec<String> {
        let safe = |s: &str| shown_safely(&scanner.redact(s).text);
        let mut lines = Vec::new();
        let mut saved = Vec::new();
        for c in &self.changes {
            let value = text(&c.value);
            let (what, was) = match c.key.as_str() {
                "model" => (
                    "lead",
                    self.lead
                        .as_ref()
                        .filter(|m| full(m) == value && !m.one_m)
                        .map_or(value, |m| model_name(&m.model)),
                ),
                "effortLevel" => ("lead effort", value),
                _ => (c.target.as_str(), value),
            };
            let line = safe(&format!(
                "Your {what} was {was} from {} ({}).",
                c.file(&self.paths),
                c.key
            ));
            eprintln!("fusor: {line}");
            lines.push(line);
            saved.push(c.destination(&self.paths));
        }
        let result = match self.commit() {
            Ok(()) if saved.is_empty() => return lines,
            Ok(()) => {
                let last = saved.pop().unwrap();
                let keys = if saved.is_empty() {
                    last
                } else {
                    format!("{} and {last}", saved.join(", "))
                };
                format!("Saved {keys} in {}.", self.file())
            }
            Err(e) => {
                // Freeze eligibility before the session is created. No source
                // is complete until its settings have been saved.
                if self.initial {
                    let _ = self.before.save(&self.paths);
                }
                format!(
                    "Could not save {}. Keeping the old settings for this run. Fusor will retry next time.",
                    error(e)
                )
            }
        };
        let result = safe(&result);
        eprintln!("fusor: {result}");
        lines.push(result);
        lines
    }
}

fn error(e: NotSaved) -> String {
    match e {
        NotSaved::NotAnObject(p) => format!("{} is not a JSON object", p.display()),
        NotSaved::KeyNotAnObject(p, k) => format!("{k} in {} is not an object", p.display()),
        NotSaved::Io(p, e) => format!("{}: {e}", p.display()),
    }
}

fn child<'a>(
    doc: &'a mut Map<String, Value>,
    key: &str,
    saving: bool,
) -> Result<&'a mut Map<String, Value>, String> {
    let v = doc.entry(key).or_insert_with(|| json!({}));
    if !saving && !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut()
        .ok_or_else(|| format!("{key} is not an object"))
}

fn question(
    text: Vec<String>,
    labels: impl IntoIterator<Item = String>,
    marked: usize,
) -> Question {
    Question {
        text,
        rows: labels
            .into_iter()
            .map(|label| Row {
                label,
                detail: None,
                not_offered: None,
            })
            .collect(),
        marked: Some(marked),
        footer: "↑ ↓ to move · Enter selects · Esc cancels".into(),
    }
}

impl Proposal {
    /// Keep the normal pre-chat questions. Changing one answer never commits
    /// the others until the person has seen the resulting defaults together.
    pub async fn ask(
        &mut self,
        io: &mut impl Prompts,
        import: &Import<'_>,
        ctx: Interactive<'_>,
        available: &BTreeSet<ProviderId>,
    ) -> Result<(), u8> {
        let safe = |s: &str| shown_safely(&import.scanner.redact(s).text);
        let mut lines = self.preview();
        let mut lead = self.lead().cloned();
        if let Some(m) = &lead
            && let Err(why) = ctx.check_folder(m, available)
        {
            lines.push(safe(&format!(
                "Suggested lead {m} {why}. Choose a different lead or leave it unset."
            )));
            lead = None;
        }
        let mut sidekick = None;
        let mut effort = self.effort().map(str::to_owned);
        let mut models = Vec::new();
        for entry in fusor_provider::catalogue::MODELS {
            for (provider, id) in entry.references() {
                let model = ModelRef {
                    provider,
                    model: id.into(),
                };
                if ctx.check_folder(&model, available).is_ok() {
                    models.push(model);
                }
            }
        }
        if let Some(m) = &lead
            && !models.contains(m)
        {
            models.push(m.clone());
        }
        enum Edit {
            Save,
            Lead,
            Sidekick,
            Effort,
            Skip,
        }
        loop {
            let mut rows = vec![(Edit::Save, "Save these defaults".to_string())];
            if self.deferred.is_empty()
                && ctx.settings.personal_lead_choice().is_none()
                && ctx.flags.0.is_none()
                && !ctx
                    .settings
                    .lead_choice()
                    .is_some_and(|s| matches!(s.scope, Scope::Managed | Scope::Flag))
            {
                rows.push((
                    Edit::Lead,
                    format!(
                        "Lead → {}",
                        lead.as_ref().map_or("unset".into(), ToString::to_string)
                    ),
                ));
            }
            if ctx.settings.personal_sidekick_choice().is_none() && ctx.flags.1.is_none() {
                let shown = if self.solo {
                    "none".into()
                } else {
                    sidekick
                        .as_ref()
                        .map_or("unset".into(), ToString::to_string)
                };
                rows.push((Edit::Sidekick, format!("Sidekick → {shown}")));
            }
            if self.effort().is_some() {
                rows.push((
                    Edit::Effort,
                    format!("Shared effort → {}", effort.as_deref().unwrap_or("unset")),
                ));
            }
            rows.push((Edit::Skip, "Leave all suggestions unset".into()));
            let q = question(
                lines.iter().map(|s| safe(s)).collect(),
                rows.iter().map(|(_, s)| safe(s)),
                0,
            );
            let edit = match io.question(q).await {
                Answer::Interrupt => return Err(exit::INTERRUPTED),
                Answer::Esc => return Err(exit::USAGE),
                Answer::Row(i) => &rows[i].0,
            };
            match edit {
                Edit::Save => {
                    self.select(lead.as_ref(), sidekick.as_ref(), effort.as_deref());
                    break;
                }
                Edit::Skip => {
                    self.changes.clear();
                    break;
                }
                Edit::Effort => {
                    let mut values = vec!["low", "medium", "high", "unset"];
                    if let Some(high @ ("xhigh" | "max")) = self.effort() {
                        values.push(high);
                    }
                    let mark = values
                        .iter()
                        .position(|v| Some(*v) == effort.as_deref())
                        .unwrap_or(3);
                    let q = question(
                        vec!["Effort for both models".into()],
                        values.iter().map(|v| v.to_string()),
                        mark,
                    );
                    match io.question(q).await {
                        Answer::Row(i) => effort = (i != 3).then(|| values[i].to_owned()),
                        Answer::Interrupt => return Err(exit::INTERRUPTED),
                        Answer::Esc => {}
                    }
                }
                Edit::Lead | Edit::Sidekick => {
                    let is_lead = matches!(edit, Edit::Lead);
                    let selected = if is_lead { &mut lead } else { &mut sidekick };
                    let mut labels = models
                        .iter()
                        .map(|m| {
                            let rates = ctx
                                .prices
                                .as_ref()
                                .ok()
                                .and_then(|p| crate::launch_plan::list_rates(p, m))
                                .unwrap_or_default();
                            safe(&format!("{m}   {rates}"))
                        })
                        .collect::<Vec<_>>();
                    let role = if is_lead { "lead" } else { "sidekick" };
                    let mark = models
                        .iter()
                        .position(|m| selected.as_ref() == Some(m))
                        .unwrap_or(labels.len());
                    labels.push("Leave unset".into());
                    if !is_lead {
                        labels.push("None (lead alone)".into());
                    }
                    let q = question(
                        vec![format!(
                            "Choose a {role}. List prices per million tokens, input/output."
                        )],
                        labels,
                        mark,
                    );
                    match io.question(q).await {
                        Answer::Row(i) => {
                            *selected = models.get(i).cloned();
                            if !is_lead {
                                self.solo = i > models.len();
                            }
                        }
                        Answer::Interrupt => return Err(exit::INTERRUPTED),
                        Answer::Esc => {}
                    }
                }
            }
        }
        let doc = self.original.as_object().cloned().unwrap_or_default();
        self.settings = import.merged(self.apply(doc, false).map_err(|_| exit::FAILED)?);
        self.commit().map_err(|e| {
            io.say(&safe(&format!("Could not save defaults: {}", error(e))));
            exit::FAILED
        })?;
        if self.changes.is_empty() {
            io.say("No Claude settings copied.");
        } else {
            io.say(&format!("Saved defaults in {}.", self.file()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusor_config::load_settings;
    use std::fs;

    #[test]
    fn a_choice_made_while_the_preview_is_open_is_not_overwritten() {
        let f = crate::launch::tests::Fixture::new();
        let p = f.process();
        let paths = &p.paths;
        fs::create_dir_all(&paths.fusor_dir).unwrap();
        fs::create_dir_all(&paths.claude_dir).unwrap();
        fs::write(
            paths.claude_dir.join("settings.json"),
            r#"{"model":"sonnet","maxBudgetUsd":8}"#,
        )
        .unwrap();
        let (settings, _) = load_settings(paths, &p.fs, TrustState::Untrusted, None);
        let proposal = Proposal::personal(&p, &settings, &[ProviderId::Anthropic].into()).unwrap();
        let file = paths.fusor_dir.join("settings.json");
        let edited = r#"{"lead":{"model":"opus"},"maxBudgetUsd":0}"#;
        fs::write(&file, edited).unwrap();
        let lead = proposal.lead().cloned();
        assert!(proposal.save(lead.as_ref(), None, None).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), edited);
        assert!(!paths.fusor_dir.join(STATE).exists());
    }
}
