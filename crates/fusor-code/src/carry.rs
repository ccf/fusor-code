//! One-time settings import. The only long-lived inputs are the personal
//! Fusor file and the set of sources still to check. A new checkout never
//! joins that set, even on its second launch.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use fusor_config::{
    ConfigPaths, MODEL_ALIASES, MergedSettings, ReadFs, Scope, TrustState,
    load_settings_with_personal, personal_import_defaults, read_imports_reporting,
};
use fusor_protocol::{AgentRole, Effort, ModelRef, ProviderId};
use fusor_secrets::Scanner;
use fusor_store::SessionHistory;
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{model_name, shown_safely};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::defaults::{NotSaved, Personal, SettingsLock, is_claude_path};
use crate::headless::{ModelChoices, ModelSource, ResolvedModel, RunArgs, parse_budget};
use crate::launch_plan::{Interactive, Prompts, shown_path};
use crate::{Launch, credentials, exit};

const STATE: &str = "settings-import.json";
const STATE_VERSION: u32 = 1;
const ATTRIBUTION: [&str; 2] = ["commit", "pr"];
const FOLDER: [&str; 4] = [
    "model",
    "effortLevel",
    "autoCompactEnabled",
    "autoCompactWindow",
];

fn attribution_keys() -> impl Iterator<Item = String> {
    ATTRIBUTION
        .into_iter()
        .map(|field| format!("attribution.{field}"))
}

/// Store outstanding keys, not a global "done" bit. Keep the identity of an
/// imported personal lead so it does not mask a second folder's old lead.
/// An explicitly chosen personal lead outranked every Claude model.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Pending {
    // Zero in memory means we read the original unversioned state.
    #[serde(default)]
    version: u32,
    #[serde(default)]
    dynamic_lead: bool,
    // A folder can have asked for the default pairing even when another
    // lead was imported as the person's fallback everywhere else.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    dynamic_folders: BTreeSet<PathBuf>,
    // Keep a rejected alias pending for repair, but only warn once.
    // Key the notice by alias and a digest. Never store the refused value.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    reported_aliases: BTreeSet<String>,
    personal: BTreeSet<String>,
    folders: BTreeMap<PathBuf, BTreeSet<String>>,
    imported_lead: Option<String>,
    defaults_chosen: bool,
    // A record from before attribution lacks its keys. Seed them once, without a new
    // version, so an older binary can still read the record.
    #[serde(default)]
    attribution_seeded: bool,
    /// The pending personal keys that `fusor setup` showed and the person left. Only setup
    /// offers them again: a launch neither asks about them nor carries them over. An older
    /// binary ignores this, and carries them over as it does any pending key.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    left_in_setup: BTreeSet<String>,
}

#[derive(PartialEq)]
enum History {
    New,
    Upgrading,
    Saved,
}

/// Cache the two files together for launch or setup. Otherwise a slow
/// provider check can pair old settings with another launch's new state.
/// A missing home needs no lock and stays absent if the person cancels.
pub(crate) fn snapshot_fs(
    launch: &Launch,
) -> Result<(fusor_config::OnceFs<'_>, Option<String>), String> {
    let home = &launch.paths.fusor_dir;
    let failed = |e| format!("{}: {e}", shown_path(home, &launch.paths.home));
    let (_lock, busy) = match std::fs::File::open(home) {
        Ok(dir) => match fusor_config::lock_settings_shared(&dir, home) {
            Ok(()) => (Some(dir), None),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                (None, Some(shown_safely(&e.to_string())))
            }
            Err(e) => return Err(failed(e)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None),
        Err(e) => return Err(failed(e)),
    };
    Ok((read_snapshot(launch), busy))
}

/// Capture the settings together even when a diagnostic read cannot take the lock.
pub(crate) fn read_snapshot(launch: &Launch) -> fusor_config::OnceFs<'_> {
    let home = &launch.paths.fusor_dir;
    let snapshot = fusor_config::OnceFs::new(&launch.fs);
    // Even on timeout, read state first. A settings rename can then
    // leave us with a pending import and its saved value, never a new
    // completion record paired with an old file missing the cap.
    // OnceFs caches errors as well. Let the normal loaders report them.
    let _ = snapshot.read(&home.join(STATE));
    let _ = snapshot.read(&home.join("settings.json"));
    snapshot
}

impl Pending {
    fn from_file(paths: &ConfigPaths, fs: &dyn ReadFs) -> Result<Option<Self>, String> {
        let file = paths.fusor_dir.join(STATE);
        let path = shown_path(&file, &paths.home);
        let bytes = match fs.read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{path}: {e}")),
        };
        let recover = |reason: &str| {
            format!(
                "{path} {reason}. You can delete this file to recheck Claude settings. \
                 Fusor keeps saved settings, but you give up repository choices not yet carried over \
                 and removed imports may return."
            )
        };
        let invalid = |_| recover("is corrupt");
        let doc: Value = serde_json::from_slice(&bytes).map_err(invalid)?;
        if let Some(v) = doc.get("version").and_then(Value::as_u64)
            && v != u64::from(STATE_VERSION)
        {
            return Err(recover(&format!("has unsupported version {v}")));
        }
        let mut state: Self = serde_json::from_value(doc).map_err(invalid)?;
        if !state.attribution_seeded {
            state.attribution_seeded = true;
            state.personal.extend(attribution_keys());
        }
        Ok(Some(state))
    }

    fn read(
        paths: &ConfigPaths,
        fs: &dyn ReadFs,
        warnings: &mut Vec<String>,
    ) -> Result<(Self, History), String> {
        if let Some(state) = Self::from_file(paths, fs)? {
            return Ok((state, History::Saved));
        }
        let home = &paths.fusor_dir;
        // Snapshot only roots. Inspect a folder's settings when it is next
        // used and trusted, never while visiting another repository.
        let mut folders = BTreeMap::new();
        let mut history = History::New;
        if home.join("sessions").is_dir() {
            let store = SessionHistory::read(home).map_err(|e| e.to_string())?;
            let list = store.sessions().map_err(|e| e.to_string())?;
            for (id, _) in list.unreadable {
                warnings.push(format!("skipped session {id} during settings import because its meta.json could not be read."));
            }
            for (id, meta) in list.sessions {
                if meta.parent.is_some() {
                    continue;
                }
                history = History::Upgrading;
                if folders.contains_key(&meta.project_root) {
                    continue;
                }
                let Ok(journal) = store.read_journal(&id) else {
                    let root = shown_path(&meta.project_root, &paths.home);
                    warnings.push(format!("skipped {root} during settings import because session {id}'s journal.jsonl could not be read."));
                    continue;
                };
                if !journal.iter().any(|r| {
                    matches!(
                        r.entry,
                        fusor_protocol::journal::JournalEntry::FolderFiles { loaded: false }
                    )
                }) {
                    folders.insert(meta.project_root, FOLDER.map(String::from).into());
                }
            }
        }
        let personal = FOLDER
            .into_iter()
            .chain(["maxBudgetUsd"])
            .chain(MODEL_ALIASES.map(|(alias, _)| alias))
            .map(String::from)
            .chain(attribution_keys())
            .collect();
        Ok((
            Self {
                version: STATE_VERSION,
                dynamic_lead: false,
                dynamic_folders: BTreeSet::new(),
                reported_aliases: BTreeSet::new(),
                personal,
                folders,
                imported_lead: None,
                defaults_chosen: false,
                attribution_seeded: true,
                left_in_setup: BTreeSet::new(),
            },
            history,
        ))
    }

    /// Only retire the keys this proposal completed. Other launches may
    /// have finished a different repository or unmasked different flags.
    fn complete(&mut self, before: &Self, after: &Self) {
        self.version = STATE_VERSION;
        self.reported_aliases
            .extend(after.reported_aliases.iter().cloned());
        for root in after.dynamic_folders.difference(&before.dynamic_folders) {
            if self
                .folders
                .get(root)
                .is_some_and(|keys| keys.contains("model"))
            {
                self.dynamic_folders.insert(root.clone());
            }
        }
        if self.personal.contains("model") && !after.personal.contains("model") {
            self.imported_lead.clone_from(&after.imported_lead);
            self.dynamic_lead = after.dynamic_lead;
        }
        self.defaults_chosen |= after.defaults_chosen;
        self.personal
            .retain(|key| !before.personal.contains(key) || after.personal.contains(key));
        let left = &mut self.left_in_setup;
        left.retain(|key| !before.left_in_setup.contains(key));
        left.extend(after.left_in_setup.iter().cloned());
        left.retain(|key| self.personal.contains(key));
        self.folders.retain(|root, keys| {
            if let Some(prior) = before.folders.get(root) {
                keys.retain(|key| {
                    !prior.contains(key)
                        || after
                            .folders
                            .get(root)
                            .is_some_and(|left| left.contains(key))
                });
            }
            !keys.is_empty()
        });
    }

    /// Leave a personal key to the next setup.
    fn leave(&mut self, key: &str) {
        self.personal.insert(key.into());
        self.left_in_setup.insert(key.into());
    }

    /// Keep a personal key pending because its value is refused. Setup says so, and the next
    /// launch reads it again, also if an earlier setup left it.
    fn refuse(&mut self, key: &str) {
        self.personal.insert(key.into());
        self.left_in_setup.remove(key);
    }

    fn save(&self, paths: &ConfigPaths) -> Result<(), NotSaved> {
        let file = paths.fusor_dir.join(STATE);
        let failed = |e| NotSaved::Io(file.clone(), e);
        if is_claude_path(&file, &paths.claude_dir) {
            return Err(failed(io::Error::other(
                "refusing to write to Claude Code's files",
            )));
        }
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

fn source_path(scope: Scope, paths: &ConfigPaths) -> PathBuf {
    match scope.folder_file() {
        Some(file) => paths.project_root.join(file),
        None if scope == Scope::User => paths.claude_dir.join("settings.json"),
        None => paths.fusor_dir.join("settings.json"),
    }
}

impl Change {
    /// The person's own answer.
    fn own(key: &str, value: &str) -> Self {
        Self {
            source: Scope::FusorUser,
            key: key.into(),
            original: Value::Null,
            target: key.into(),
            value: json!(value),
        }
    }

    fn file(&self, paths: &ConfigPaths) -> String {
        if let Some(file) = self.source.folder_file() {
            return file.to_owned();
        }
        shown_path(&source_path(self.source, paths), &paths.home)
    }

    /// The name under which the record holds this one while it is pending.
    fn pending_key(&self) -> &str {
        if let Some(alias) = self.target.strip_prefix("modelAliases.") {
            alias
        } else if self.target.starts_with("attribution.") {
            // Both Claude spellings of the commit opt-out share one decision.
            &self.target
        } else {
            &self.key
        }
    }

    /// Whether the model screen asks about it.
    fn on_screen(&self) -> bool {
        matches!(
            self.target.as_str(),
            "lead.model" | "pairEffort" | "effortLevel"
        )
    }

    fn still_pending(&self, state: &Pending, paths: &ConfigPaths) -> bool {
        if self.source.is_repo() {
            state
                .folders
                .get(&paths.project_root)
                .is_some_and(|keys| keys.contains(&self.key))
        } else {
            let key = self.pending_key();
            // Explicit answers in setup are edits, even after an import.
            (self.source == Scope::FusorUser && key == self.key) || state.personal.contains(key)
        }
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

/// Flags which can mask a pending import. Setup has no launch flags.
#[derive(Clone, Copy)]
pub(crate) struct ImportFlags<'a> {
    pub settings: Option<&'a std::path::Path>,
    pub model: bool,
    pub effort: bool,
    pub budget: bool,
    /// Explicit previews explain pending rejections without quoting inputs
    /// or changing which notices a future launch will show.
    pub preview_only: bool,
}

impl<'a> From<&'a RunArgs> for ImportFlags<'a> {
    fn from(args: &'a RunArgs) -> Self {
        Self {
            settings: args.settings.as_deref(),
            model: args.model.is_some(),
            effort: args.effort.is_some(),
            budget: args.max_budget_usd.is_some(),
            preview_only: false,
        }
    }
}

/// Use the settings bytes that passed the launch's trust check for each
/// trial, even when the account or the person's answer takes time.
pub(crate) struct Import<'a> {
    pub launch: &'a Launch,
    pub fs: &'a dyn ReadFs,
    pub scanner: &'a Scanner,
    pub trust: TrustState,
    pub args: Option<ImportFlags<'a>>,
    pub resuming: bool,
}

impl Import<'_> {
    fn merged(&self, doc: Map<String, Value>) -> MergedSettings {
        load_settings_with_personal(
            &self.launch.paths,
            self.fs,
            self.trust,
            self.args.and_then(|a| a.settings),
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
        self.propose_with_diagnostics(settings, available, ask, check)
            .map_err(|(error, _)| error)
    }

    /// Reports also need diagnostics from the part of the proposal that
    /// succeeded before a later setting (for example the budget) failed.
    pub fn propose_with_diagnostics(
        &self,
        settings: &MergedSettings,
        available: &BTreeSet<ProviderId>,
        ask: bool,
        check: impl Fn(&ModelRef) -> Result<(), String>,
    ) -> Result<Proposal, (String, ImportDiagnostics)> {
        let paths = &self.launch.paths;
        let mut diagnostics = ImportDiagnostics::default();
        let (pending, history) = match Pending::read(paths, self.fs, &mut diagnostics.warnings) {
            Ok(state) => state,
            Err(error) => return Err((error, diagnostics)),
        };
        let review = self.args.is_none() || (ask && history == History::New);
        let mut proposal = Proposal {
            paths: paths.clone(),
            before: pending.clone(),
            initial: history != History::Saved,
            settings: settings.clone(),
            diagnostics,
            explained: Vec::new(),
            blocked: BTreeMap::new(),
            changes: vec![],
            deferred: vec![],
            lead: None,
            trial_lead: None,
            unavailable: None,
            review,
            solo: false,
            pending,
            original: Value::Null,
        };
        // A launch sets aside what setup left, so nothing here offers or retires it.
        let pending = &mut proposal.pending;
        let mut left = BTreeSet::new();
        if self.args.is_some() {
            let keys = &pending.left_in_setup;
            left = pending
                .personal
                .extract_if(.., |k| keys.contains(k))
                .collect();
        }
        let populated = self.populate(&mut proposal, settings, available, ask, check);
        let pending = &mut proposal.pending;
        pending.personal.extend(left);
        // Setup offers all of it again, except what policy hides.
        let keys = &pending.personal;
        pending.left_in_setup.retain(|k| keys.contains(k));
        match populated {
            Ok(()) => Ok(proposal),
            Err(error) => Err((error, proposal.diagnostics)),
        }
    }

    fn populate(
        &self,
        proposal: &mut Proposal,
        settings: &MergedSettings,
        available: &BTreeSet<ProviderId>,
        ask: bool,
        check: impl Fn(&ModelRef) -> Result<(), String>,
    ) -> Result<(), String> {
        let paths = &self.launch.paths;
        let root = &paths.project_root;
        let review = proposal.review;
        let preview_only = self.args.is_some_and(|flags| flags.preview_only);
        let pending = &mut proposal.pending;
        let folder = self.trust == TrustState::Trusted && pending.folders.contains_key(root);
        pending.version = STATE_VERSION;
        let dynamic = self.trust == TrustState::Trusted && pending.dynamic_folders.contains(root);
        if self.args.is_some() && pending.personal.is_empty() && !folder && !dynamic {
            return Ok(());
        }
        let doc = self
            .fs
            .read(&paths.fusor_dir.join("settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
            .unwrap_or_default();
        proposal.original = Value::Object(doc.clone());
        let (own, imported) = personal_import_defaults(paths, doc.clone(), self.trust);
        let mut rejected = BTreeMap::new();
        let imports = read_imports_reporting(
            paths,
            self.fs,
            if folder {
                TrustState::Trusted
            } else {
                TrustState::Untrusted
            },
            |scope, var, id| {
                rejected.insert((scope, var.to_owned()), id.to_owned());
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
            let Some((source, id, malformed)) = [Scope::FusorUser, Scope::User]
                .into_iter()
                .find_map(|scope| {
                    if let Some(id) = rejected.get(&(scope, var.to_owned())) {
                        return Some((scope, id.as_str(), true));
                    }
                    Some((scope, original(scope, "env")?.get(var)?.as_str()?, false))
                })
            else {
                continue;
            };
            if temporary(&format!("/modelAliases/{alias}")) {
                pending.personal.insert(alias.into());
                continue;
            }
            let secret = !scanner.redact(id).hits.is_empty();
            if secret || malformed {
                let file = shown_path(&source_path(source, paths), &paths.home);
                let reason = if secret {
                    "it looks like a secret"
                } else {
                    "it contains whitespace or control characters"
                };
                let value = if secret || preview_only {
                    "[redacted]".to_owned()
                } else {
                    format!("anthropic:{id}")
                };
                let warning = format!("skipped env.{var} in {file} because {reason}.");
                pending.refuse(alias);
                // An active dependency always stops, even if the unused
                // override was already reported on an earlier launch.
                let failure = format!("cannot use alias {alias} ({value}). Fusor {warning}");
                proposal
                    .blocked
                    .insert(alias, shown_safely(&scanner.redact(&failure).text));
                let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes()));
                let notice = format!("{alias}:{digest}");
                // Launch warns once. Explicit previews keep explaining a still
                // pending override without writing the acknowledgement.
                if pending.reported_aliases.insert(notice) || preview_only {
                    proposal.diagnostics.warnings.push(warning);
                    proposal.explained.push((source, "env"));
                }
                continue;
            }
            if !aliases.value["modelAliases"].is_object() {
                aliases.value["modelAliases"] = json!({});
            }
            aliases.value["modelAliases"][alias] = json!(id);
            proposal.changes.push(Change {
                source,
                key: format!("env.{var}"),
                original: json!(id),
                target: format!("modelAliases.{alias}"),
                value: json!(id),
            });
        }
        for field in ATTRIBUTION {
            let target = format!("attribution.{field}");
            let pointer = format!("/attribution/{field}");
            if !pending.personal.remove(&target) || own.pointer(&pointer).is_some() {
                continue;
            }
            // read_imports keeps only personal opt-outs. Prefer the current
            // spelling when both turn off commit attribution.
            let (key, value) =
                if let Some(v) = original(Scope::User, "attribution").and_then(|a| a.get(field)) {
                    (target.clone(), v)
                } else if field == "commit"
                    && let Some(v) = original(Scope::User, "includeCoAuthoredBy")
                {
                    ("includeCoAuthoredBy".into(), v)
                } else {
                    continue;
                };
            if temporary(&pointer) || settings.folder_file(&pointer).is_some() {
                pending.personal.insert(target);
                continue;
            }
            proposal.changes.push(Change {
                source: Scope::User,
                key,
                original: value.clone(),
                target,
                value: json!(""),
            });
        }
        let models = ModelChoices {
            session_sidekick: None,
            settings: &aliases,
            available,
            flags: (None, None),
            resuming: false,
            env: &self.launch.env,
        };
        let personal_lead = own
            .pointer("/lead/model")
            .or_else(|| own.get("model"))
            .and_then(Value::as_str);
        // Without a record, a saved lead belongs to the person even if
        // Claude names the same model. Keep it out of the frozen pending
        // set too, in case an unrelated import is interrupted.
        if proposal.initial && personal_lead.is_some() {
            proposal.before.personal.remove("model");
        }
        // Only a recorded write can establish provenance. A pending
        // model alone can also mean that a flag masked it on a prior run.
        let explicit_lead =
            personal_lead.is_some() && personal_lead != pending.imported_lead.as_deref();
        if pending.personal.contains("model") {
            if personal_lead.is_some() && !explicit_lead {
                pending.defaults_chosen = true;
            } else {
                // An interrupted write may never have reached settings.json.
                pending.imported_lead = None;
            }
        }
        let flags = self.args;
        for key in FOLDER.into_iter().chain(["maxBudgetUsd"]) {
            let pointer = format!("/{key}");
            let masked = match key {
                "model" => {
                    self.resuming
                        || flags.is_some_and(|f| f.model)
                        || settings
                            .lead_choice()
                            .is_some_and(|s| matches!(s.scope, Scope::Managed | Scope::Flag))
                        || (settings.lead_choice().is_some_and(|s| s.scope.is_repo())
                            && models
                                .choose_role(AgentRole::Lead, Some(&check), &mut Vec::new())
                                .is_ok_and(|role| role.source.folder().is_some()))
                }
                "effortLevel" => {
                    flags.is_some_and(|f| f.effort)
                        || settings
                            .lead_effort()
                            .is_some_and(|s| s.scope != Scope::FusorUser)
                }
                "maxBudgetUsd" => flags.is_some_and(|f| f.budget) || temporary(&pointer),
                _ => temporary(&pointer) || settings.folder_file(&pointer).is_some(),
            };
            let personal = pending.personal.remove(key)
                && !has(&own, key)
                && original(Scope::User, key).is_some();
            let local = folder
                && pending
                    .folders
                    .get_mut(root)
                    .is_some_and(|keys| keys.remove(key))
                && !imported.as_ref().is_some_and(|v| has(v, key))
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
                "effortLevel" if review && ask => "pairEffort",
                _ => key,
            };
            // Try the folder first, so an unusable personal fallback cannot
            // break a working folder. Also save the personal choice for elsewhere.
            let mut folder_won =
                key == "model" && (dynamic || imported.as_ref().is_some_and(|v| has(v, "model")));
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
                        if matches!(name, "default" | "opusplan") {
                            let file = change.file(paths);
                            proposal.explained.push((source, "model"));
                            proposal.diagnostics.notices.push(format!("{file} (model) requested {name}, which uses the default pairing. Leaving lead.model unset."));
                            if source.is_repo() {
                                folder_won = true;
                                pending.dynamic_folders.insert(root.clone());
                            } else {
                                pending.dynamic_lead = true;
                            }
                            continue;
                        }
                        if let Some(failure) =
                            model_alias(name).and_then(|alias| proposal.blocked.get(alias))
                        {
                            if source.is_repo() {
                                pending.folders.get_mut(root).unwrap().insert(key.into());
                            } else {
                                pending.refuse(key);
                            }
                            if !review {
                                if folder_won {
                                    continue;
                                }
                                return Err(format!("{failure} The lead is still pending."));
                            }
                            proposal.unavailable = Some(format!(
                                "The {name} lead is pending until the alias is fixed."
                            ));
                            continue;
                        }
                        let origin = ModelSource::File(
                            source,
                            source.folder_file().map_or_else(
                                || paths.claude_dir.join("settings.json"),
                                |file| root.join(file),
                            ),
                        );
                        let choice = match models.resolve(AgentRole::Lead, Some(name), origin) {
                            Ok(choice) => choice,
                            Err(_) if source.is_repo() => continue,
                            Err(_) if folder_won => {
                                pending.personal.insert(key.into());
                                continue;
                            }
                            Err(e) if review => {
                                if !ask {
                                    pending.refuse(key);
                                }
                                let file = change.file(paths);
                                let reason = format!("model {name} from {file} cannot run: {e}");
                                proposal.unavailable =
                                    Some(shown_safely(&scanner.redact(&reason).text));
                                continue;
                            }
                            Err(_) if preview_only => {
                                return Err(format!(
                                    "invalid model setting in {}. Use a model alias or a full provider:model reference.",
                                    change.file(paths)
                                ));
                            }
                            Err(e) => return Err(scanner.redact(&e.to_string()).text),
                        };
                        let resolved = choice.model.expect("a lead cannot be disabled");
                        if source.is_repo() && check(&resolved.model).is_err() {
                            continue;
                        }
                        let id = full(&resolved);
                        if !scanner.redact(&id).hits.is_empty() {
                            if preview_only {
                                return Err(format!(
                                    "The model setting contains a secret in {}.",
                                    change.file(paths)
                                ));
                            }
                            return Err("a model setting contains a secret".into());
                        }
                        change.value = json!(id);
                        if !folder_won {
                            proposal.trial_lead = Some(choice.source);
                        }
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
                            if !review || !ask {
                                pending.imported_lead = Some(id);
                            }
                            proposal.lead = Some(resolved);
                        }
                    }
                    "maxBudgetUsd" => {
                        if let Err(reason) = budget(original) {
                            return Err(if preview_only {
                                format!("{reason} ({})", change.file(paths))
                            } else {
                                reason
                            });
                        }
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
        // Hide only our own imported fallback, and only in the trial file.
        // An explicit Fusor edit or a repository lead still wins.
        let default_pair = self.trust == TrustState::Trusted
            && pending.dynamic_folders.contains(root)
            && !explicit_lead;
        if default_pair || !proposal.changes.is_empty() || !proposal.deferred.is_empty() {
            let mut trial = proposal.apply(doc, None)?;
            if default_pair && let Some(Value::Object(lead)) = trial.get_mut("lead") {
                lead.remove("model");
            }
            proposal.settings = self.merged(trial);
        }
        Ok(())
    }
}

fn has(file: &Value, key: &str) -> bool {
    match key {
        "model" => file.pointer("/lead/model").is_some() || file.get("model").is_some(),
        "effortLevel" => file.get("pairEffort").is_some() || file.get("effortLevel").is_some(),
        _ => file.get(key).is_some(),
    }
}

pub(crate) fn model_alias(name: &str) -> Option<&'static str> {
    let name = name.strip_prefix("anthropic:").unwrap_or(name);
    let name = name
        .strip_suffix("[1m]")
        .or_else(|| name.strip_suffix("[1M]"))
        .unwrap_or(name);
    fusor_provider::catalogue::MODELS
        .iter()
        .find(|m| m.override_var.is_some() && m.aliases.contains(&name))?
        .aliases
        .first()
        .copied()
}

#[derive(Default)]
pub(crate) struct ImportDiagnostics {
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
}

impl ImportDiagnostics {
    pub fn lines(&self) -> impl Iterator<Item = &String> {
        self.warnings.iter().chain(&self.notices)
    }
}

/// Only the active role depending on this alias needs to be refused.
pub(crate) struct AliasRefusal {
    pub role: AgentRole,
    pub alias: &'static str,
    pub message: String,
}

pub(crate) struct Proposal {
    paths: ConfigPaths,
    pending: Pending,
    before: Pending,
    initial: bool,
    pub diagnostics: ImportDiagnostics,
    // Keys already explained by a diagnostic without a trial file change.
    explained: Vec<(Scope, &'static str)>,
    blocked: BTreeMap<&'static str, String>,
    changes: Vec<Change>,
    deferred: Vec<Change>,
    original: Value,
    lead: Option<ResolvedModel>,
    // Origin of a lead in the trial file until the settings write succeeds.
    trial_lead: Option<ModelSource>,
    unavailable: Option<String>,
    settings: MergedSettings,
    review: bool,
    solo: bool,
}

/// The label and actual input path for a proposed setting. Never retain the
/// original value in a report, particularly for an environment override.
pub(crate) struct ImportSource {
    pub label: String,
    pub file: PathBuf,
}

pub(crate) type ImportSources = BTreeMap<String, ImportSource>;

impl Proposal {
    /// Consume the trial merge without making the proposal eligible for a save.
    pub fn into_preview(mut self) -> (MergedSettings, ImportSources, ImportDiagnostics) {
        let mut sources = ImportSources::new();
        let paths = &self.paths;
        let mut used = |file: &PathBuf, key: &str| {
            if let Some(keys) = self.settings.unused_claude_keys.get_mut(file) {
                let name = key.split('.').next().unwrap_or_default();
                keys.retain(|k| k != name);
            }
        };
        for (scope, key) in self.explained {
            used(&source_path(scope, paths), key);
        }
        for change in self.changes.iter().chain(&self.deferred) {
            let file = source_path(change.source, paths);
            used(&file, &change.key);
            // Folder choices are proposed first, before the personal fallback
            // that will also be saved for use elsewhere.
            sources
                .entry(change.target.clone())
                .or_insert_with(|| ImportSource {
                    label: format!(
                        "pending import from {} ({})",
                        change.file(paths),
                        change.key
                    ),
                    file,
                });
        }
        // A flag or policy can defer a valid key until a later launch.
        self.settings.unused_claude_keys.retain(|file, keys| {
            let pending = if *file == self.paths.claude_dir.join("settings.json") {
                Some(&self.pending.personal)
            } else {
                self.pending.folders.get(&self.paths.project_root)
            };
            if let Some(pending) = pending {
                keys.retain(|key| !pending.contains(key));
            }
            !keys.is_empty()
        });
        (self.settings, sources, self.diagnostics)
    }

    pub fn personal(
        launch: &Launch,
        fs: &dyn ReadFs,
        settings: &MergedSettings,
        available: &BTreeSet<ProviderId>,
        non_interactive: bool,
    ) -> Result<Self, String> {
        let (_, scanner) = crate::launch::keys_and_scanner(launch);
        let proposal = Import {
            launch,
            fs,
            scanner: &scanner,
            trust: TrustState::Untrusted,
            args: None,
            resuming: false,
        }
        .propose(settings, available, !non_interactive, |_| Ok(()))?;
        proposal.report_skips(&scanner, None, |line| eprintln!("fusor: {line}"));
        Ok(proposal)
    }

    /// Named choices outside the pair must also respect a refused alias import.
    pub fn refused_alias(&self, name: &str) -> Option<String> {
        self.blocked.get(model_alias(name)?).cloned()
    }

    /// [`Self::refused_alias`] for a chat, which outlives the proposal.
    pub fn refusals(&self) -> impl Fn(&str) -> Option<String> + Send + Sync + 'static {
        let blocked = self.blocked.clone();
        move |name| blocked.get(model_alias(name)?).cloned()
    }

    /// Check the name that actually wins for each active role. A higher
    /// choice, a skipped repository model, or a literal ID can make a
    /// refused override irrelevant to this launch.
    pub fn check_aliases(
        &self,
        ctx: Interactive<'_>,
        available: &BTreeSet<ProviderId>,
    ) -> Result<(), AliasRefusal> {
        self.check_role_aliases(
            ctx.launch,
            ctx.flags,
            ctx.recorded.is_some(),
            // A sidekick chosen in chat was recorded by its full name, not an alias.
            ctx.may_delegate && ctx.session_sidekick().is_none(),
            available,
            |m| ctx.check_folder(m, available),
        )
    }

    /// Offline previews check the same alias dependencies, using only local
    /// price and access information to decide which repository choices win.
    pub fn check_role_aliases(
        &self,
        launch: &Launch,
        flags: (Option<&str>, Option<&str>),
        resuming: bool,
        may_delegate: bool,
        available: &BTreeSet<ProviderId>,
        check: impl Fn(&ModelRef) -> Result<(), String>,
    ) -> Result<(), AliasRefusal> {
        if self.blocked.is_empty() {
            return Ok(());
        }
        // The old file override outranked the shell. Even an invalid
        // lower-priority variable must not hide the refused file value.
        let env = MODEL_ALIASES
            .into_iter()
            .filter(|(alias, _)| !self.blocked.contains_key(alias))
            .filter_map(|(_, var)| Some((var.to_owned(), launch.env.get(var)?.clone())))
            .collect();
        let choices = ModelChoices {
            session_sidekick: None,
            settings: &self.settings,
            flags,
            env: &env,
            resuming,
            available,
        };
        for (role, flag) in [(AgentRole::Lead, flags.0), (AgentRole::Sidekick, flags.1)] {
            if role == AgentRole::Sidekick && !may_delegate {
                continue;
            }
            let Ok(choice) = choices.choose_role(role, Some(&check), &mut Vec::new()) else {
                // Let the normal planner diagnose malformed names.
                continue;
            };
            let name = match choice.source {
                ModelSource::Flag(_) => flag,
                ModelSource::File(scope, path) => self
                    .settings
                    .model_choices(role)
                    .find(|s| s.scope == scope && s.file == path)
                    .map(|s| s.value),
                _ => None,
            };
            if let Some(alias) = name.and_then(model_alias)
                && let Some(message) = self.blocked.get(alias)
            {
                return Err(AliasRefusal {
                    role,
                    alias,
                    message: message.clone(),
                });
            }
        }
        Ok(())
    }

    pub fn report_skips(
        &self,
        scanner: &Scanner,
        reported: Option<&str>,
        mut say: impl FnMut(String),
    ) {
        for line in &self.diagnostics.warnings {
            if reported.is_some_and(|reason| reason.contains(line)) {
                continue;
            }
            say(shown_safely(&scanner.redact(line).text));
        }
    }

    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// Whether the lead was left unset on purpose, for the default pairing to fill.
    pub fn keeps_default(&self) -> bool {
        self.pending.dynamic_lead || !self.deferred.is_empty()
    }

    /// The file that the suggested lead and effort come from.
    pub fn source(&self) -> Option<String> {
        let change = self.changes.iter().find(|c| c.on_screen())?;
        Some(change.file(&self.paths))
    }

    pub fn leave_lead_unset(&self) -> bool {
        self.unavailable.is_some() || self.pending.dynamic_lead || !self.deferred.is_empty()
    }

    pub fn defer_lead(&mut self) {
        self.pending.refuse("model");
        self.pending
            .imported_lead
            .clone_from(&self.before.imported_lead);
        self.changes.retain(|change| change.target != "lead.model");
        self.lead = None;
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
        self.changes.is_empty() && self.unavailable.is_none() && self.diagnostics.notices.is_empty()
    }
    pub fn skip_defaults(&self) -> bool {
        self.pending.defaults_chosen
            || self
                .pending
                .dynamic_folders
                .contains(&self.paths.project_root)
            || self.pending.dynamic_lead
            || !self.is_empty()
            || !self.deferred.is_empty()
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
        let mut lines = self.lines(|_| true);
        lines.extend(self.diagnostics.notices.clone());
        lines.extend(self.unavailable.clone());
        lines
    }

    /// The changes that `which` keeps, under the file each one comes from.
    fn lines(&self, which: impl Fn(&Change) -> bool) -> Vec<String> {
        let show = |v: &Value| match v.as_str() {
            Some("") => v.to_string(),
            _ => text(v),
        };
        let mut lines = Vec::new();
        let mut last = None;
        for change in self.changes.iter().filter(|c| which(c)) {
            let file = change.file(&self.paths);
            if last.as_ref() != Some(&file) {
                lines.push(format!("From {file}    Save in {}", self.file()));
                last = Some(file);
            }
            lines.push(shown_safely(&format!(
                "{}  {}  →  {}  {}",
                change.key,
                show(&change.original),
                change.target,
                show(&change.value)
            )));
        }
        lines
    }

    // Apply exactly the same leaves to a trial file and at save time. The
    // real write checks the latest file again before merging into it.
    fn apply(
        &self,
        mut doc: Map<String, Value>,
        state: Option<&Pending>,
    ) -> Result<Map<String, Value>, String> {
        let saving = state.is_some();
        for change in self
            .changes
            .iter()
            .chain(self.deferred.iter().filter(|_| !saving))
        {
            // A concurrent launch may already have saved this leaf, and
            // the owner may have edited or even deleted it since then.
            if state.is_some_and(|s| !change.still_pending(s, &self.paths)) {
                continue;
            }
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
            if dest.get(key) == Some(&change.value) {
                continue;
            }
            if saving && (changed || dest.get(key) != before.get(key)) {
                return Err(format!("{} changed during launch", change.target));
            }
            dest.insert(key.into(), change.value.clone());
        }
        Ok(doc)
    }

    fn commit(&self) -> Result<(), NotSaved> {
        if self.changes.is_empty() && !self.initial && self.before == self.pending {
            return Ok(());
        }
        let lock = SettingsLock::acquire(&self.paths.fusor_dir)?;
        // The snapshot was for preview and planning. Merge the completed
        // keys into the state that accompanies the file at save time.
        let current = Pending::from_file(&self.paths, &lock.reader)
            .map_err(|e| NotSaved::Io(self.paths.fusor_dir.join(STATE), io::Error::other(e)))?;
        let start = current.as_ref().unwrap_or(&self.before);
        let mut next = start.clone();
        next.complete(&self.before, &self.pending);
        if !self.changes.is_empty() {
            // Freeze eligibility before the first settings rename. An
            // automatic upgrade can still start a session if saving fails,
            // so do this even before trying to read a malformed file.
            let freeze = current.is_none();
            if freeze && !self.review {
                self.before.save(&self.paths)?;
            }
            lock.update_settings(&self.paths.claude_dir, |doc, file| {
                if !self.review
                    && file.starts_with(&self.paths.project_root)
                    && self.paths.project_root.join(".git").exists()
                {
                    return Err(NotSaved::Io(
                        file.into(),
                        io::Error::other("the personal settings file points into this checkout"),
                    ));
                }
                for key in ["lead", "sidekick", "critic", "modelAliases", "attribution"] {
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
                    .apply(std::mem::take(doc), Some(start))
                    .map_err(|e| NotSaved::Io(file.into(), io::Error::other(e)))?;
                // Stage the exact personal import, even if an earlier
                // launch already froze the sources. Leave model pending
                // until the settings rename succeeds. A stale proposal
                // cannot mark a lead another launch has already completed.
                if start.personal.contains("model")
                    && let Some(lead) = self
                        .changes
                        .iter()
                        .find(|c| c.source == Scope::User && c.target == "lead.model")
                {
                    let mut writing = start.clone();
                    writing.imported_lead = Some(text(&lead.value));
                    writing.save(&self.paths)?;
                } else if freeze && self.review {
                    // Do not record a preview that failed the edit check.
                    start.save(&self.paths)?;
                }
                Ok(())
            })?;
        }
        // Record completion last. Interrupted writes can recover against
        // the frozen pending set and accept identical leaves on retry.
        if current.as_ref() != Some(&next) {
            next.save(&self.paths).map_err(|e| match e {
                NotSaved::Io(file, e) if !self.changes.is_empty() => NotSaved::Record(file, e),
                e => e,
            })?;
        }
        Ok(())
    }

    /// Save the reviewed lead to work alone.
    pub fn lead_alone(&mut self) {
        self.solo = true;
    }

    /// Confirm the reviewed roles and effort independently. An omitted role
    /// leaves its existing spelling and all other fields alone.
    pub fn save(
        mut self,
        lead: Option<&ModelRef>,
        sidekick: Option<&ModelRef>,
        effort: Option<&str>,
    ) -> Result<bool, NotSaved> {
        self.select(lead, sidekick, effort);
        self.commit()?;
        Ok(!self.changes.is_empty())
    }

    /// The settings that the model screen does not ask about, for a review of their own.
    pub fn others(&self) -> Vec<String> {
        self.lines(|c| !c.on_screen())
    }

    /// Save [`Self::others`].
    pub fn save_others(&mut self) -> Result<(), NotSaved> {
        let others = self.take_others();
        self.answer_others(others)
    }

    /// Leave [`Self::others`] for the next setup.
    pub fn leave_others(&mut self) -> Result<(), NotSaved> {
        for change in self.take_others() {
            self.pending.leave(change.pending_key());
        }
        self.answer_others(vec![])
    }

    fn take_others(&mut self) -> Vec<Change> {
        self.changes.extract_if(.., |c| !c.on_screen()).collect()
    }

    /// Record the answer at once and save `others`. A lead or an effort suggested beside them
    /// stays as setup would leave it, so whatever ends the model screen loses neither.
    fn answer_others(&mut self, others: Vec<Change>) -> Result<(), NotSaved> {
        let answered = self.pending.clone();
        self.leave_models();
        let asked = std::mem::replace(&mut self.changes, others);
        let saved = self.commit();
        self.pending = answered;
        self.changes = asked;
        saved
    }

    /// Leave the lead and the effort that Claude Code's settings suggest for the next setup.
    /// Without a suggestion nothing changes. A lead that waits for its alias was not offered.
    fn leave_models(&mut self) {
        let named = self.lead.is_some() || self.unavailable.is_some() || self.asks_for_default();
        for (key, suggested) in [("model", named), ("effortLevel", self.effort().is_some())] {
            if suggested
                && self.before.personal.contains(key)
                && !self.pending.personal.contains(key)
            {
                self.pending.leave(key);
            }
        }
        self.pending.dynamic_lead = self.before.dynamic_lead;
        self.pending.defaults_chosen = self.before.defaults_chosen;
        self.pending
            .imported_lead
            .clone_from(&self.before.imported_lead);
    }

    /// Whether Claude Code's `model` asks for the default pairing, and setup has not yet
    /// recorded it.
    fn asks_for_default(&self) -> bool {
        self.pending.dynamic_lead && !self.before.dynamic_lead
    }

    /// Esc on the model screen. Returns whether something is left for the next setup.
    pub fn leave(mut self) -> Result<bool, NotSaved> {
        self.leave_models();
        self.changes.retain(|c| !c.on_screen());
        let left = !self.pending.left_in_setup.is_empty();
        if left || self.before.left_in_setup != self.pending.left_in_setup {
            self.commit()?;
        }
        Ok(left)
    }

    /// Enter on the model screen. A suggested lead keeps its exact name when it is picked, and
    /// a suggested effort left alone stays the lead's own.
    /// Returns each key it wrote with its value, and the error if the import record alone
    /// could not follow.
    pub fn save_picks(
        mut self,
        picks: &Personal<'_>,
    ) -> Result<(Vec<String>, Option<NotSaved>), NotSaved> {
        // A write cut short leaves the rest to the next setup, not to a launch.
        let answered = self.pending.clone();
        self.leave_models();
        // What an earlier setup left stays named here, so that a refusal clears its mark.
        let left = self.pending.left_in_setup.iter().cloned();
        self.before.left_in_setup.extend(left);
        self.pending = answered;
        let effort = self.changes.extract_if(.., |c| c.target == "pairEffort");
        let effort: Vec<_> = effort.collect();
        self.select(picks.lead, None, picks.pair_effort.map(Effort::as_str));
        if picks.pair_effort.is_none() {
            self.changes.extend(effort.into_iter().map(|c| Change {
                target: "effortLevel".into(),
                ..c
            }));
        }
        for (target, value) in [
            ("sidekick.model", picks.sidekick),
            ("critic.model", picks.critic),
        ] {
            if let Some(value) = value {
                self.changes.push(Change::own(target, value));
            }
        }
        let record = match self.commit() {
            Err(e @ NotSaved::Record(..)) => Some(e),
            other => other.map(|()| None)?,
        };
        let saved = self.changes.iter();
        let saved = saved.map(|c| format!("{} {}", c.target, text(&c.value)));
        Ok((saved.collect(), record))
    }

    fn select(
        &mut self,
        lead: Option<&ModelRef>,
        sidekick: Option<&ModelRef>,
        effort: Option<&str>,
    ) {
        // Keep the mapped leaf (including its source and [1m]) if the
        // person accepts it. A replacement is their own explicit choice.
        let accepted = self.lead.as_ref().filter(|r| Some(&r.model) == lead);
        self.changes.retain(|c| {
            c.target != "pairEffort" && (c.target != "lead.model" || accepted.is_some())
        });
        let lead = if let Some(suggestion) = accepted {
            self.pending.imported_lead = Some(full(suggestion));
            None
        } else {
            self.trial_lead = lead.map(|_| ModelSource::Session);
            lead.map(ToString::to_string)
        };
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
                self.changes.push(Change::own(key, &v));
            }
        }
    }

    pub fn credit_unsaved_lead(&self, source: &mut ModelSource, saved: bool) {
        if matches!(source, ModelSource::File(Scope::FusorUser, _))
            && let Some(origin) = &self.trial_lead
            && (!saved
                || self
                    .deferred
                    .iter()
                    .any(|c| origin.folder() == c.source.folder_file()))
        {
            *source = origin.clone();
        }
    }

    #[cfg(test)]
    pub fn upgrade(&self, scanner: &Scanner) -> (Vec<String>, bool) {
        self.upgrade_with(scanner, |line| eprintln!("fusor: {line}"))
    }

    /// Return the opening notices and whether the import was saved.
    pub fn upgrade_with(
        &self,
        scanner: &Scanner,
        mut say: impl FnMut(&str),
    ) -> (Vec<String>, bool) {
        let safe = |s: &str| shown_safely(&scanner.redact(s).text);
        let mut lines = Vec::new();
        let mut saved = Vec::new();
        for notice in &self.diagnostics.notices {
            let line = safe(notice);
            say(&line);
            lines.push(line);
        }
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
                _ if c.target.starts_with("attribution.") => (c.target.as_str(), "off".into()),
                _ => (c.target.as_str(), value),
            };
            let line = safe(&format!(
                "Your {what} was {was} from {} ({}).",
                c.file(&self.paths),
                c.key
            ));
            say(&line);
            lines.push(line);
            saved.push(c.destination(&self.paths));
        }
        let committed = self.commit();
        let wrote = committed.is_ok();
        let result = match committed {
            Ok(()) if saved.is_empty() => return (lines, wrote),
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
                let reason = match e {
                    NotSaved::Io(_, e) if e.kind() == io::ErrorKind::TimedOut => e.to_string(),
                    other => format!("Could not save {}", error(other)),
                };
                format!(
                    "{reason}. Keeping the old settings for this run. Fusor will retry next time."
                )
            }
        };
        let result = safe(&result);
        say(&result);
        lines.push(result);
        (lines, wrote)
    }
}

pub(crate) fn error(e: NotSaved) -> String {
    match e {
        NotSaved::NotAnObject(p) => format!("{} is not a JSON object", p.display()),
        NotSaved::KeyNotAnObject(p, k) => format!("{k} in {} is not an object", p.display()),
        NotSaved::Taken(p, k) => format!("{} already sets {k}", p.display()),
        NotSaved::Io(p, e) | NotSaved::Record(p, e) => format!("{}: {e}", p.display()),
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
    /// Return any timeout notice so it survives the chat's first redraw.
    pub async fn ask(
        &mut self,
        io: &mut impl Prompts,
        import: &Import<'_>,
        ctx: Interactive<'_>,
        available: &BTreeSet<ProviderId>,
    ) -> Result<Option<String>, u8> {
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
        self.settings = import.merged(self.apply(doc, None).map_err(|_| exit::FAILED)?);
        match self.commit() {
            Ok(()) => {}
            Err(NotSaved::Io(_, e)) if e.kind() == io::ErrorKind::TimedOut => {
                let line = safe(&format!(
                    "{e}. Using these settings for this run. Fusor will retry the import next time."
                ));
                io.say(&line);
                return Ok(Some(line));
            }
            Err(e) => {
                io.say(&safe(&format!("Could not save defaults: {}", error(e))));
                return Err(exit::FAILED);
            }
        }
        if self.changes.is_empty() {
            io.say("No Claude settings copied.");
        } else {
            io.say(&format!("Saved defaults in {}.", self.file()));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod preview_tests {
    use super::*;
    use fusor_config::load_settings;
    use std::fs;

    #[test]
    fn freezing_an_unrelated_import_does_not_put_an_existing_lead_up_for_recovery() {
        let f = crate::launch::tests::Fixture::new();
        let p = f.process();
        let paths = &p.paths;
        fs::create_dir_all(&paths.fusor_dir).unwrap();
        fs::create_dir_all(&paths.claude_dir).unwrap();
        fs::write(
            paths.fusor_dir.join("settings.json"),
            r#"{"lead":{"model":"anthropic:claude-opus-5-5"}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_dir.join("settings.json"),
            r#"{"model":"opus","maxBudgetUsd":3}"#,
        )
        .unwrap();
        let (settings, _) = load_settings(paths, &p.fs, TrustState::Untrusted, None);
        let propose = || {
            Proposal::personal(&p, &p.fs, &settings, &[ProviderId::Anthropic].into(), true).unwrap()
        };
        let first = propose();
        // Interrupt the save with only the frozen starting state on disk.
        first.before.save(paths).unwrap();
        let retry = propose();
        assert_eq!(retry.pending.imported_lead, None);
        assert!(!first.before.personal.contains("model"));
    }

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
        let proposal =
            Proposal::personal(&p, &p.fs, &settings, &[ProviderId::Anthropic].into(), false)
                .unwrap();
        let file = paths.fusor_dir.join("settings.json");
        let edited = r#"{"lead":{"model":"opus"},"maxBudgetUsd":0}"#;
        fs::write(&file, edited).unwrap();
        let lead = proposal.lead().cloned();
        assert!(proposal.save(lead.as_ref(), None, None).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), edited);
        assert!(!paths.fusor_dir.join(STATE).exists());
    }
}
