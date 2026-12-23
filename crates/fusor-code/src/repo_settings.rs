//! Saving models for a trusted repository. Preview without a lock, then merge again
//! under the lock when the user answers. Only these five fields can be shared.

mod lossless;

use std::collections::BTreeSet;
use std::fs::{File, Permissions};
use std::io::{self, BufReader, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

use fusor_config::{
    ConfigPaths, FOLDER_SETTINGS_CAP, MergedSettings, NotBounded, Scope, Setting,
    lock_settings_exclusive,
};
use fusor_protocol::{AgentRole, Effort};
use fusor_provider::models::{parse_model_ref, same_model};
use fusor_secrets::Scanner;
use fusor_supervisor::profile::LevelName;
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, open, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde_json::{Map, Value, json};

use crate::headless::{ModelSource, Skipped, routed_one_m};

const SETTINGS: &str = ".fusor/settings.json";
pub(crate) const LOCAL: &str = ".fusor/settings.local.json";
const IGNORE: &[u8] = b"/.fusor/settings.local.json";

pub(crate) struct Choices {
    /// Full, resolved references, including any explicit context request.
    lead: Option<String>,
    /// "none" only for deliberate solo use. Never save a forced solo run.
    sidekick: Option<String>,
    /// A full reference, or a deliberate "auto" or "none". An unset critic stays unset.
    critic: Option<String>,
    /// Local values may fill a missing field but never replace a shared choice.
    local: BTreeSet<&'static str>,
    /// A rejected shared choice stays in the checkout. Its fallback is personal.
    kept: Vec<String>,
    /// Leave unselected settings alone, including the level for a model-only save.
    pair_effort: Option<Effort>,
    level: Option<LevelName>,
}

pub(crate) struct Preview {
    choices: Choices,
    previous: Vec<Change>,
    lines: Vec<String>,
    sharing: Vec<String>,
}

#[derive(PartialEq)]
struct Change {
    key: &'static str,
    old: Option<String>,
    new: Option<Value>,
}

impl Change {
    fn show(&self, scanner: &Scanner, local: bool) -> String {
        let key = self.key;
        let old = self.old.as_ref().map(|s| json!(scanner.redact(s).text));
        match (old, &self.new) {
            (Some(old), Some(new)) if local => {
                format!("{key}: local override {new} stays local. Shared choice {old} unchanged.")
            }
            (None, Some(new)) if local => {
                format!("{key}: local value {new} becomes the shared choice.")
            }
            (Some(old), None) => format!("{key}: {old} (replaced by lead.model)"),
            (Some(old), Some(new)) if old == *new => format!("{key}: {new} (unchanged)"),
            (Some(old), Some(new)) => format!("{key}: {old} -> {new}"),
            (_, Some(new)) => format!("{key}: {new}"),
            (None, None) => unreachable!("only an existing key can be removed"),
        }
    }
}

/// Check before resolving the models as well as before writing. A linked destination
/// must not supply the choices being proposed. The actual opens also use NOFOLLOW.
pub(crate) fn check_targets(paths: &ConfigPaths) -> Result<(), String> {
    let root = paths
        .project_root
        .canonicalize()
        .map_err(|e| e.to_string())?;
    for name in [".fusor", SETTINGS, ".gitignore"] {
        let Ok(meta) = root.join(name).symlink_metadata() else {
            continue;
        };
        if meta.is_symlink() {
            return Err(format!("Refusing to write through a symlink at {name}."));
        }
        if meta.is_file() && meta.nlink() > 1 {
            return Err(format!("Refusing to share a hard-linked file at {name}."));
        }
    }
    // Check the reverse direction too: a personal or local file can itself name
    // the shared file. Do not change it indirectly by replacing its target.
    let private = [
        paths.fusor_dir.join("settings.json"),
        paths.claude_dir.join("settings.json"),
        root.join(".fusor/settings.local.json"),
        root.join(".claude/settings.json"),
        root.join(".claude/settings.local.json"),
    ];
    for name in [SETTINGS, ".gitignore"] {
        let file = root.join(name);
        if crate::defaults::is_claude_path(&file, &paths.claude_dir)
            || private.iter().any(|p| names_target(p, &file, 64))
        {
            return Err(format!(
                "Refusing to write {name} because it also holds personal, local or Claude Code settings."
            ));
        }
    }
    Ok(())
}

/// canonicalize alone misses a dangling link to a file (or its parent) that
/// this save would create. Bound link traversal even when a link points to itself.
fn names_target(path: &Path, target: &Path, remaining: usize) -> bool {
    if path == target {
        return true;
    }
    if let Ok(resolved) = path.canonicalize() {
        return resolved == target;
    }
    if remaining == 0 {
        return false;
    }
    if let Ok(link) = path.read_link() {
        return names_target(&path.with_file_name(link), target, remaining - 1);
    }
    path.file_name() == target.file_name()
        && path
            .parent()
            .zip(target.parent())
            .is_some_and(|(a, b)| names_target(a, b, remaining - 1))
}

/// Whether the person has trusted this folder as it is now. Read a fresh store for
/// each decision.
pub(crate) fn trusted(
    store: &fusor_config::TrustStore,
    paths: &ConfigPaths,
    fs: &dyn fusor_config::ReadFs,
) -> Result<bool, String> {
    let lookup = store.lookup(&paths.project_root);
    let Some(accepted) = lookup.rules() else {
        return Ok(lookup.is_tree());
    };
    check_targets(paths)?;
    let now = fusor_config::folder_rules(paths, fs).counted();
    Ok(crate::first_run::gained(&now, accepted).is_empty())
}

fn read_shared(paths: &ConfigPaths) -> Result<Map<String, Value>, String> {
    check_targets(paths)?;
    let root = open(&paths.project_root, directory_flags(), Mode::empty()).map_err(failed)?;
    match openat(&root, ".fusor", directory_flags(), Mode::empty()) {
        Ok(dir) => Ok(settings(&dir.into()).map_err(failed)?.0),
        Err(Errno::NOENT) => Ok(Map::new()),
        Err(e) => Err(failed(e)),
    }
}

/// A generic reader can fail on an out-of-range number before the preview.
/// Use the writer's diagnostic there too so the user knows which number to fix.
pub(crate) fn check_settings(paths: &ConfigPaths) -> Result<(), String> {
    read_shared(paths).map(drop)
}

fn shared_model<'a>(doc: &'a Map<String, Value>, role: &str) -> Option<&'a str> {
    doc.get(role)?.get("model")?.as_str()
}

/// Explain a shared choice that was skipped. It stays in the file as written.
fn kept_choice<'a>(
    choices: impl Iterator<Item = Setting<'a, &'a str>>,
    reasons: &[String],
) -> Option<String> {
    let (choice, reason) = choices
        .zip(reasons)
        .find(|(s, _)| s.scope == Scope::FusorProject)?;
    let key = choice.pointer.trim_start_matches('/').replace('/', ".");
    Some(format!("{key} unchanged ({}). {reason}", choice.value))
}

impl Choices {
    /// The models a chat is using, which the person chose to share as they are, and the effort
    /// they set there.
    pub fn in_use(
        lead: String,
        sidekick: Option<String>,
        critic: Option<String>,
        pair_effort: Option<Effort>,
    ) -> Self {
        Self {
            lead: Some(lead),
            sidekick,
            critic,
            local: BTreeSet::new(),
            kept: Vec::new(),
            pair_effort,
            level: None,
        }
    }

    /// Keep the winning source for each role. A rejected local choice can
    /// fall through to a working shared choice, but a rejected shared choice
    /// must never be replaced with a personal fallback.
    pub fn new(
        settings: &MergedSettings,
        skipped: &Skipped,
        lead: Result<(String, ModelSource), String>,
        sidekick: Result<(String, ModelSource), String>,
        pair_effort: Option<Effort>,
        level: Option<LevelName>,
        critic: (&[String], Result<(String, ModelSource), String>),
    ) -> Result<Self, String> {
        let mut kept = Vec::new();
        let mut local = BTreeSet::new();
        let is_local =
            |source: &ModelSource| matches!(source, ModelSource::File(Scope::FusorLocal, _));
        let mut pair = |role, key, reasons: &[String], selected: Result<_, String>| {
            if let Some(line) = kept_choice(settings.model_choices(role), reasons) {
                kept.push(line);
                return Ok::<_, String>(None);
            }
            let (model, source) = selected?;
            if is_local(&source) {
                local.insert(key);
            }
            Ok(Some(model))
        };
        let lead = pair(AgentRole::Lead, "lead.model", &skipped.lead, lead)?;
        let sidekick = pair(
            AgentRole::Sidekick,
            "sidekick.model",
            &skipped.sidekick,
            sidekick,
        )?;
        // Don't turn the built-in level into the only change after both roles fell back.
        let level = level.filter(|&l| {
            l != LevelName::default() || kept.len() < 2 || settings.level_choice().is_some()
        });
        if settings
            .sidekick_effort()
            .is_some_and(|s| s.scope == Scope::FusorLocal && pair_effort == Some(s.value))
        {
            local.insert("pairEffort");
        }
        if settings.level_choice().is_some_and(|s| {
            s.scope == Scope::FusorLocal && level.map(LevelName::as_str) == Some(s.value)
        }) {
            local.insert("profile.level");
        }
        let (reasons, selected) = critic;
        let critic = match (kept_choice(settings.critic_choices(), reasons), selected) {
            (Some(line), _) => {
                kept.push(line);
                None
            }
            // Leave an inherited critic unset for the next person to choose.
            (None, Ok((_, ModelSource::Default))) => None,
            (None, Ok((choice, source))) => {
                if is_local(&source) {
                    local.insert("critic.model");
                }
                Some(choice)
            }
            // The critic is optional, so its failure never blocks the pair.
            (None, Err(reason)) => {
                kept.push(format!("critic.model not saved. {reason}"));
                None
            }
        };
        Ok(Self {
            lead,
            sidekick,
            critic,
            local,
            kept,
            pair_effort,
            level,
        })
    }

    pub fn preview(mut self, paths: &ConfigPaths, scanner: &Scanner) -> Result<Preview, String> {
        if [&self.lead, &self.sidekick, &self.critic]
            .into_iter()
            .flatten()
            .any(|id| !scanner.scan(id).is_empty())
        {
            return Err("Refusing to share a model name containing a credential.".into());
        }
        let mut doc = read_shared(paths)?;
        // Keep the original choices for the concurrency check. Redact for the
        // preview before escaping quotes and control characters.
        let original = doc.clone();
        let mut previous = self.merge(&mut doc).map_err(failed)?;
        if let Some(name) = Self::critic_matching_lead(&doc) {
            // Leave a critic already in the file as written.
            let shared = shared_model(&original, "critic").is_some();
            // A skipped shared critic has already been explained.
            let mut kept = self.kept.iter();
            if !kept.any(|l| l.starts_with("critic.model unchanged")) {
                let outcome = if shared { "unchanged" } else { "not saved" };
                self.kept.push(format!(
                    "critic.model {outcome}. {name} must be different from the shared lead."
                ));
            }
            // Keep a local override to explain that it stays local.
            if !shared || !self.local.contains("critic.model") {
                self.critic = None;
                doc = original;
                previous = self.merge(&mut doc).map_err(failed)?;
            }
        }
        for line in &mut self.kept {
            *line = scanner.redact(line).text;
        }
        let mut lines = self.kept.clone();
        let mut sharing = Vec::new();
        for change in &previous {
            let local = self.local.contains(change.key);
            let line = change.show(scanner, local);
            if local {
                if change.old.is_some() {
                    self.kept.push(line.clone());
                } else {
                    sharing.push(line.clone());
                }
            }
            lines.push(line);
        }
        Ok(Preview {
            choices: self,
            previous,
            lines,
            sharing,
        })
    }

    /// A local choice or a skipped shared one can differ from the file, so
    /// launch's comparison does not cover the next person's lead and critic.
    fn critic_matching_lead(doc: &Map<String, Value>) -> Option<String> {
        let critic = shared_model(doc, "critic")?;
        let lead = shared_model(doc, "lead").or_else(|| doc.get("model")?.as_str())?;
        let [critic, lead] = [critic, lead]
            .map(|name| parse_model_ref(routed_one_m(name).unwrap_or(name), &|_| None).ok());
        let critic = critic?;
        same_model(&critic, &lead?).then(|| fusor_tui::model_name(&critic))
    }

    /// Return exactly the selected fields, with both old and proposed values.
    fn merge(&self, doc: &mut Map<String, Value>) -> io::Result<Vec<Change>> {
        let mut changes = Vec::new();
        let mut record = |key, old, new| {
            let old = match old {
                Some(Value::String(text)) => Some(text),
                None => None,
                _ => {
                    return Err(io::Error::other(format!(
                        "expected {key} to be a JSON string"
                    )));
                }
            };
            changes.push(Change { key, old, new });
            Ok(())
        };
        if self.lead.is_some()
            && !self.local.contains("lead.model")
            && let Some(model) = doc.shift_remove("model")
        {
            record("model", Some(model), None)?;
        }
        for (key, value) in [
            ("lead.model", self.lead.as_ref().map(|m| json!(m))),
            ("sidekick.model", self.sidekick.as_ref().map(|m| json!(m))),
            ("critic.model", self.critic.as_ref().map(|m| json!(m))),
            ("pairEffort", self.pair_effort.map(|e| json!(e))),
            (
                "profile.level",
                self.level.map(|level| json!(level.as_str())),
            ),
        ] {
            let Some(value) = value else { continue };
            // Check the current document both at preview and under the lock.
            // A legacy model is an existing lead even without a lead object.
            if self.local.contains(key) {
                let shared = match key.split_once('.') {
                    Some(("lead", "model")) => doc
                        .get("lead")
                        .and_then(|lead| lead.get("model"))
                        .or_else(|| doc.get("model")),
                    Some((parent, field)) => doc.get(parent).and_then(|obj| obj.get(field)),
                    None => doc.get(key),
                };
                if let Some(existing) = shared {
                    record(key, Some(existing.clone()), Some(value))?;
                    continue;
                }
            }
            let (object, field) = if let Some((parent, field)) = key.split_once('.') {
                let object = doc
                    .entry(parent)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| {
                        io::Error::other(format!("expected {parent} to be a JSON object"))
                    })?;
                (object, field)
            } else {
                (&mut *doc, key)
            };
            let old = object.insert(field.into(), value.clone());
            record(key, old, Some(value))?;
        }
        Ok(changes)
    }
}

/// One message with the lines that explain a save which stopped.
pub(crate) fn with_lines(mut error: String, lines: &[String]) -> String {
    for line in lines {
        error.push(' ');
        error.push_str(line);
    }
    error
}

fn failed(error: impl std::fmt::Display) -> String {
    format!("Could not save {SETTINGS}. The file was left alone. {error}")
}

impl Preview {
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// A fallback alone must never cause a write, including to .gitignore.
    /// A selected field still counts when the previous run already saved it.
    pub fn check_changes(&self) -> Result<(), String> {
        if self.previous.is_empty() {
            return Err(format!(
                "Nothing was written. {}",
                self.choices.kept.join(" ")
            ));
        }
        Ok(())
    }

    /// What was saved, and whether `.gitignore` could be updated as well. An error means that
    /// the settings were not written.
    pub fn save(&self, paths: &ConfigPaths) -> Result<(Vec<String>, Result<(), String>), String> {
        self.check_changes()?;
        let mut result = self.choices.kept.clone();
        match self.save_files(paths, &mut result) {
            Ok(ignored) => Ok((result, ignored)),
            Err(error) => Err(with_lines(error, &result)),
        }
    }

    fn save_files(
        &self,
        paths: &ConfigPaths,
        result: &mut Vec<String>,
    ) -> Result<Result<(), String>, String> {
        let root = File::from(
            open(&paths.project_root, directory_flags(), Mode::empty()).map_err(failed)?,
        );
        lock_settings_exclusive(&root, &paths.project_root).map_err(failed)?;
        check_targets(paths)?;
        let saved = self.write_settings(&root).map_err(failed)?;
        // These values are now shared even if updating .gitignore fails.
        result.extend_from_slice(&self.sharing);
        let project = &paths.project_root;
        let status = if saved {
            format!("Saved {SETTINGS}.")
        } else {
            format!("{SETTINGS} unchanged.")
        };
        // Respect the checkout's rules (including negations). Excludes private
        // to this clone won't protect the next person who checks it out.
        let updated = match check_ignore(&root, project, LOCAL, IgnoreQuery::WorktreeRule).and_then(
            |matched| {
                if matched {
                    Ok(false)
                } else {
                    update_ignore(&root)
                }
            },
        ) {
            Ok(updated) => updated,
            Err(e) => {
                return Ok(Err(format!("{status} Could not update .gitignore. {e}")));
            }
        };
        result.push(match (saved, updated) {
            (_, true) => format!("{status} Updated .gitignore."),
            (true, false) => status,
            (false, false) => "Nothing needed changing.".into(),
        });
        for (file, expected, warning) in [
            (
                LOCAL,
                true,
                format!(
                    "Git does not ignore {LOCAL}. Check for a negation in your ignore rules before committing."
                ),
            ),
            (
                SETTINGS,
                false,
                format!("Git ignores {SETTINGS}. Check your ignore rules before committing."),
            ),
        ] {
            match check_ignore(&root, project, file, IgnoreQuery::Effective) {
                Ok(ignored) if ignored == expected => {}
                Ok(_) => result.push(format!("fusor: warning: {warning}")),
                Err(error) => result.push(format!(
                    "fusor: warning: Could not verify Git ignore rules for {file}. {error}"
                )),
            }
        }
        Ok(Ok(()))
    }

    fn write_settings(&self, root: &File) -> io::Result<bool> {
        match mkdirat(root, ".fusor", Mode::from_bits_truncate(0o755)) {
            Ok(()) | Err(Errno::EXIST) => (),
            Err(e) => return Err(e.into()),
        }
        let dir = File::from(openat(root, ".fusor", directory_flags(), Mode::empty())?);
        let (mut doc, mode) = settings(&dir)?;
        let previous = doc.clone();
        let changes = self.choices.merge(&mut doc)?;
        // A newly added shared value can turn a proposed local addition
        // into a no-op. Check the preview before reporting that outcome.
        if changes != self.previous {
            return Err(io::Error::other(
                "A choice changed since the preview. Review it and try again.",
            ));
        }
        if doc == previous {
            return Ok(false);
        }
        let mut bytes = serde_json::to_vec_pretty(&doc)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > FOLDER_SETTINGS_CAP {
            return Err(io::Error::other(NotBounded::TooLarge(FOLDER_SETTINGS_CAP)));
        }
        replace(&dir, "settings.json", mode, |staged| {
            staged.write_all(&bytes)
        })?;
        Ok(true)
    }
}

fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW
}

fn existing_file(dir: &File, name: &str) -> io::Result<Option<File>> {
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let file = match openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other(
            "expected a regular file without hard links",
        ));
    }
    Ok(Some(file))
}

fn settings(dir: &File) -> io::Result<(Map<String, Value>, Option<Permissions>)> {
    let Some(file) = existing_file(dir, "settings.json")? else {
        return Ok((Map::new(), None));
    };
    let mode = file.metadata()?.permissions();
    let mut bytes = Vec::new();
    file.take(FOLDER_SETTINGS_CAP + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FOLDER_SETTINGS_CAP {
        return Err(io::Error::other(NotBounded::TooLarge(FOLDER_SETTINGS_CAP)));
    }
    Ok((lossless::object(&bytes)?, Some(mode)))
}

/// Read-only queries, with no inherited index redirection, optional writes,
/// worktree refresh or hooks. Settings can already be staged before the first commit.
fn git(root: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"]);
    git
}

pub(crate) fn tracked(root: &Path) -> Result<bool, String> {
    if root.join(".git").exists() {
        let out = git(root)
            .args(["ls-files", "--cached", "-z", "--", LOCAL])
            .output()
            .map_err(|e| format!("Cannot check whether {LOCAL} is tracked. {e}"))?;
        if out.status.success() {
            return Ok(!out.stdout.is_empty());
        }
    }
    Err("fusor init requires a Git repository with a readable index.".into())
}

enum IgnoreQuery {
    WorktreeRule,
    Effective,
}

/// --no-index also checks a tracked path, so the ignore rules and the warning
/// that a tracked file stays tracked are independent.
fn check_ignore(root: &File, project: &Path, path: &str, query: IgnoreQuery) -> io::Result<bool> {
    use std::process::Stdio;

    // Git opens both ignore files itself and can block forever on a FIFO.
    // Check each path with NOFOLLOW and NONBLOCK before asking Git to read it.
    let dir = File::from(openat(root, ".fusor", directory_flags(), Mode::empty())?);
    existing_file(root, ".gitignore")?;
    existing_file(&dir, ".gitignore")
        .map_err(|e| io::Error::other(format!("Cannot read .fusor/.gitignore. {e}")))?;
    let mut cmd = git(project);
    cmd.args(["check-ignore", "--no-index"])
        .stderr(Stdio::null());
    let (status, matched) = match query {
        IgnoreQuery::Effective => (
            cmd.args(["--quiet", "--", path])
                .stdout(Stdio::null())
                .status()?,
            true,
        ),
        IgnoreQuery::WorktreeRule => {
            // -z separates the source from the line number unambiguously,
            // even if the excludes file has colons or non-UTF-8 bytes.
            let mut child = cmd
                .args(["--verbose", "-z", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let sent = child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(format!("{path}\0").as_bytes());
            let out = child.wait_with_output()?;
            sent?;
            // Git runs from the root. Only these two .gitignore files can
            // match a path immediately below .fusor/.
            let source = out.stdout.split(|&b| b == 0).next();
            (
                out.status,
                matches!(source, Some(b".gitignore" | b".fusor/.gitignore")),
            )
        }
    };
    match status.code() {
        Some(0) => Ok(matched),
        Some(1) => Ok(false),
        _ => Err(io::Error::other(format!(
            "git check-ignore failed for {path}."
        ))),
    }
}

/// Preserve the line endings of non-UTF-8 and very long ignore files too.
fn update_ignore(root: &File) -> io::Result<bool> {
    let mut original = existing_file(root, ".gitignore")?;
    let mut previous = None;
    let mut newline: &[u8] = b"\n";
    if let Some(file) = &mut original {
        // A private exclude for the entire .fusor directory can hide even
        // the exact line we added last time from Git's verbose report.
        let mut remaining = Some(IGNORE);
        for byte in BufReader::new(&mut *file).bytes() {
            let byte = byte?;
            if byte == b'\n' {
                if matches!(remaining, Some([])) {
                    return Ok(false);
                }
                if previous == Some(b'\r') {
                    newline = b"\r\n";
                }
                remaining = Some(IGNORE);
            } else if !matches!(remaining, Some([])) || !matches!(byte, b'\r' | b' ') {
                remaining = remaining.and_then(|rest| rest.strip_prefix(&[byte]));
            }
            previous = Some(byte);
        }
        if matches!(remaining, Some([])) {
            return Ok(false);
        }
        file.rewind()?;
    }
    let mode = original
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .map(|meta| meta.permissions());
    replace(root, ".gitignore", mode, |staged| {
        if let Some(mut file) = original {
            io::copy(&mut file, staged)?;
            if previous.is_some_and(|b| b != b'\n') {
                staged.write_all(newline)?;
            }
        }
        staged.write_all(IGNORE)?;
        staged.write_all(newline)
    })?;
    Ok(true)
}

/// Keep all operations relative to the opened directory, even if the checkout
/// replaces .fusor with a symlink. Set the final mode on the staged file so an
/// error at any step up to rename leaves the old file intact.
fn replace(
    dir: &File,
    name: &str,
    mode: Option<Permissions>,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let id = getrandom::u64().map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = format!(".fusor-{id:016x}");
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let create = if mode.is_some() { 0o600 } else { 0o644 };
    let mut staged = File::from(openat(dir, &tmp, flags, Mode::from_bits_truncate(create))?);
    let result = || -> io::Result<()> {
        write(&mut staged)?;
        if let Some(mode) = mode {
            staged.set_permissions(mode)?;
        }
        staged.sync_all()?;
        renameat(dir, &tmp, dir, name)?;
        Ok(())
    };
    result().inspect_err(|_| {
        let _ = unlinkat(dir, &tmp, AtFlags::empty());
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::first_run::tests::project;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn choices() -> Choices {
        Choices {
            lead: Some("anthropic:claude-opus-5-5[1m]".into()),
            sidekick: Some("none".into()),
            critic: None,
            local: BTreeSet::new(),
            kept: Vec::new(),
            pair_effort: Some(Effort::High),
            level: Some(LevelName::Max),
        }
    }

    #[test]
    fn a_save_merges_the_latest_file_and_keeps_modes_order_and_unselected_fields() {
        let (_dir, paths, _) = project();
        assert!(
            git(&paths.project_root)
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        let root = &paths.project_root;
        let settings = root.join(".fusor/settings.json");
        let ignore = root.join(".gitignore");
        let proposal = Choices {
            level: None,
            pair_effort: None,
            ..choices()
        };
        let preview = proposal.preview(&paths, &Scanner::empty()).unwrap();
        assert!(!root.join(".fusor").exists());
        assert!(!ignore.exists());

        fs::create_dir(root.join(".fusor")).unwrap();
        fs::write(&settings, r#"{"z":1,"lead":{"z":false,"a":"keep"},"a":2,"profile":{"level":"standard"},"pairEffort":"low"}"#).unwrap();
        fs::write(&ignore, b"target\r\n# \xff").unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o640)).unwrap();
        fs::set_permissions(&ignore, fs::Permissions::from_mode(0o664)).unwrap();
        preview.save(&paths).unwrap().1.unwrap();

        let bytes = fs::read(&settings).unwrap();
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            doc.to_string(),
            r#"{"z":1,"lead":{"z":false,"a":"keep","model":"anthropic:claude-opus-5-5[1m]"},"a":2,"profile":{"level":"standard"},"pairEffort":"low","sidekick":{"model":"none"}}"#
        );
        assert_eq!(
            fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(&ignore).unwrap().permissions().mode() & 0o777,
            0o664
        );
        assert_eq!(
            fs::read(&ignore).unwrap(),
            b"target\r\n# \xff\r\n/.fusor/settings.local.json\r\n"
        );
    }

    #[test]
    fn replace_the_old_model_spelling_and_show_what_changes() {
        let (_dir, paths, _) = project();
        assert!(
            git(&paths.project_root)
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        let settings = paths.project_root.join(".fusor/settings.json");
        fs::create_dir(settings.parent().unwrap()).unwrap();
        fs::write(
            &settings,
            r#"{"model":"sonnet","profile":{"level":"standard"}}"#,
        )
        .unwrap();
        let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
        let shown = preview.lines().join("\n");
        for name in [
            "sonnet",
            "anthropic:claude-opus-5-5[1m]",
            "standard",
            "max",
            "high",
            "none",
        ] {
            assert!(shown.contains(name), "{shown}");
        }
        preview.save(&paths).unwrap().1.unwrap();
        let doc: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        assert!(doc.get("model").is_none());
        assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5[1m]");
        assert_eq!(doc["pairEffort"], "high");
    }

    #[test]
    fn a_new_shared_lead_during_confirmation_is_not_mistaken_for_a_saved_local_choice() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let shared = root.join(SETTINGS);
        fs::create_dir(root.join(".fusor")).unwrap();
        let mut local = choices();
        local.local.insert("lead.model");
        let preview = local.preview(&paths, &Scanner::empty()).unwrap();
        // Another editor supplies every field, but picks a different lead.
        let concurrent = r#"{"model":"sonnet","sidekick":{"model":"none"},"pairEffort":"high","profile":{"level":"max"}}"#;
        fs::write(&shared, concurrent).unwrap();
        let error = preview
            .write_settings(&File::open(root).unwrap())
            .unwrap_err();
        assert!(error.to_string().contains("changed since the preview"));
        assert_eq!(fs::read_to_string(shared).unwrap(), concurrent);
    }

    #[test]
    fn a_shared_critic_changed_since_the_preview_is_not_overwritten() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let shared = root.join(SETTINGS);
        fs::create_dir(root.join(".fusor")).unwrap();
        for before in ["{}", r#"{"critic":{"model":"astra"}}"#] {
            fs::write(&shared, before).unwrap();
            let auto = Choices {
                critic: Some("auto".into()),
                ..choices()
            };
            let preview = auto.preview(&paths, &Scanner::empty()).unwrap();
            for now in [r#"{"critic":{"model":"none"}}"#, r#"{"critic":"none"}"#] {
                fs::write(&shared, now).unwrap();
                preview.save(&paths).unwrap_err();
                assert_eq!(fs::read_to_string(&shared).unwrap(), now);
                assert!(!root.join(".gitignore").exists());
            }
        }
    }

    #[test]
    fn a_choice_changed_or_broken_since_the_preview_is_not_overwritten() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let settings = root.join(".fusor/settings.json");
        fs::create_dir(root.join(".fusor")).unwrap();
        for bad in [
            r#"{"lead":{"model":"haiku"}}"#,
            "{",
            "[]",
            "null",
            r#"{"sidekick":42}"#,
            r#"{"profile":{"level":{}}}"#,
        ] {
            fs::write(&settings, "{}").unwrap();
            let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
            fs::write(&settings, bad).unwrap();
            preview.save(&paths).unwrap_err();
            assert_eq!(fs::read_to_string(&settings).unwrap(), bad);
            assert!(!root.join(".gitignore").exists());
        }
    }

    #[test]
    fn a_duplicate_key_in_any_object_is_named_without_showing_either_value() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let shared = root.join(SETTINGS);
        fs::create_dir(root.join(".fusor")).unwrap();
        for text in [
            r#"{"rating":"first-private","rating":"other-private"}"#,
            r#"{"list":[{"rating":"first-private","rat\u0069ng":"other-private"}]}"#,
        ] {
            fs::write(&shared, text).unwrap();
            let err = choices()
                .preview(&paths, &Scanner::empty())
                .err()
                .expect("must refuse a duplicate");
            assert!(err.contains("duplicate") && err.contains("rating"), "{err}");
            assert!(!err.contains("private"), "{err}");
            assert_eq!(fs::read_to_string(&shared).unwrap(), text);
            assert!(!root.join(".gitignore").exists());
        }
    }

    #[test]
    fn a_lossy_number_added_during_confirmation_is_named_and_left_alone() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let shared = root.join(SETTINGS);
        fs::create_dir(root.join(".fusor")).unwrap();
        let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
        for number in [
            "18446744073709551617",
            "-9223372036854775809",
            "0.123456789012345678901234567890",
            "1.000000000000000000001e+10",
            "1e-999",
            "1e999",
        ] {
            let text = format!(r#"{{"list":[{{"rating":{number}}}]}}"#);
            fs::write(&shared, &text).unwrap();
            let err = preview
                .write_settings(&File::open(root).unwrap())
                .unwrap_err()
                .to_string();
            assert!(err.contains(number), "{err}");
            assert_eq!(fs::read_to_string(&shared).unwrap(), text);
            assert!(!root.join(".gitignore").exists());
        }
    }

    #[test]
    fn equivalent_decimals_repeated_names_in_different_objects_and_quoted_digits_are_safe() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        let shared = root.join(SETTINGS);
        fs::create_dir(root.join(".fusor")).unwrap();
        let original = r#"{"a":{"x":1.000},"b":[{"x":-2e2},3.14000e-4,18446744073709551615],"text":"\"x\":18446744073709551617"}"#;
        fs::write(&shared, original).unwrap();
        choices()
            .preview(&paths, &Scanner::empty())
            .unwrap()
            .write_settings(&File::open(root).unwrap())
            .unwrap();
        let current: Value = serde_json::from_slice(&fs::read(shared).unwrap()).unwrap();
        let expected: Value = serde_json::from_str(original).unwrap();
        for key in ["a", "b", "text"] {
            assert_eq!(current[key], expected[key]);
        }
    }

    #[test]
    fn the_directory_open_itself_refuses_a_link_swapped_in_after_the_path_check() {
        let (_dir, paths, _) = project();
        let root = File::open(&paths.project_root).unwrap();
        let dir = paths.project_root.join(".fusor");
        fs::create_dir(&dir).unwrap();
        let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
        let outside = paths.home.join("settings.json");
        fs::write(&outside, "{}").unwrap();
        fs::remove_dir(&dir).unwrap();
        symlink(&paths.home, &dir).unwrap();
        // Bypass save's check_targets so only the directory open can stop the write.
        preview.write_settings(&root).unwrap_err();
        assert_eq!(fs::read_to_string(outside).unwrap(), "{}");
    }

    #[test]
    fn the_file_opens_themselves_refuse_links_swapped_in_after_the_path_check() {
        let (_dir, paths, _) = project();
        let root = File::open(&paths.project_root).unwrap();
        fs::create_dir(paths.project_root.join(".fusor")).unwrap();
        let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
        let shared = paths.project_root.join(SETTINGS);
        let ignore = paths.project_root.join(".gitignore");
        let outside_json = paths.home.join("outside.json");
        let outside_ignore = paths.home.join("outside.ignore");
        fs::write(&outside_json, "{}").unwrap();
        fs::write(&outside_ignore, "*.log\n").unwrap();
        symlink(&outside_json, &shared).unwrap();
        symlink(&outside_ignore, &ignore).unwrap();

        // Bypass both check_targets and Git's ignore checks to exercise the opens.
        let saved = preview.write_settings(&root);
        let updated = update_ignore(&root);
        assert!(saved.is_err() && updated.is_err(), "{saved:?}, {updated:?}");
        assert_eq!(fs::read_link(shared).unwrap(), outside_json);
        assert_eq!(fs::read_link(ignore).unwrap(), outside_ignore);
        assert_eq!(fs::read_to_string(outside_json).unwrap(), "{}");
        assert_eq!(fs::read_to_string(outside_ignore).unwrap(), "*.log\n");
    }

    #[test]
    fn links_added_after_the_preview_are_refused_even_when_dangling() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        fs::create_dir(root.join(".fusor")).unwrap();
        for link in [".fusor/settings.json", ".gitignore"] {
            let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
            symlink(paths.home.join("missing"), root.join(link)).unwrap();
            assert!(preview.save(&paths).unwrap_err().contains("symlink"));
            assert!(root.join(link).is_symlink());
            assert!(!paths.home.join("missing").exists());
            fs::remove_file(root.join(link)).unwrap();
        }
        let preview = choices().preview(&paths, &Scanner::empty()).unwrap();
        fs::remove_dir(root.join(".fusor")).unwrap();
        symlink(&paths.home, root.join(".fusor")).unwrap();
        assert!(preview.save(&paths).unwrap_err().contains("symlink"));
        assert!(!paths.home.join("settings.json").exists());
    }

    #[test]
    fn the_shared_file_cannot_be_the_personal_local_or_claude_file() {
        let (_dir, mut paths, _) = project();
        let dir = paths.project_root.join(".fusor");
        let target = dir.join("settings.json");
        let claude = paths.project_root.join(".claude/settings.json");
        symlink("../.fusor/settings.json", &claude).unwrap();
        assert!(choices().preview(&paths, &Scanner::empty()).is_err());
        fs::remove_file(claude).unwrap();
        fs::create_dir(&dir).unwrap();
        let local = dir.join("settings.local.json");
        symlink("settings.json", &local).unwrap();
        assert!(choices().preview(&paths, &Scanner::empty()).is_err());
        fs::remove_file(local).unwrap();
        fs::write(&target, "{}").unwrap();
        for alias in [
            dir.join("settings.local.json"),
            paths.project_root.join(".claude/settings.json"),
        ] {
            symlink(&target, &alias).unwrap();
            assert!(choices().preview(&paths, &Scanner::empty()).is_err());
            fs::remove_file(&alias).unwrap();
            fs::hard_link(&target, &alias).unwrap();
            assert!(check_targets(&paths).is_err());
            fs::remove_file(&alias).unwrap();
        }
        paths.fusor_dir = dir;
        assert!(choices().preview(&paths, &Scanner::empty()).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "{}");
    }

    #[test]
    fn an_existing_ignore_entry_is_left_alone_even_after_a_very_long_line() {
        let (_dir, paths, _) = project();
        assert!(
            git(&paths.project_root)
                .args(["init", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        let ignore = paths.project_root.join(".gitignore");
        let original = format!(
            "{}\r\n/.fusor/settings.local.json\r\n# other",
            "x".repeat(2 << 20)
        );
        fs::write(&ignore, original.as_bytes()).unwrap();
        choices()
            .preview(&paths, &Scanner::empty())
            .unwrap()
            .save(&paths)
            .unwrap()
            .1
            .unwrap();
        assert_eq!(fs::read(ignore).unwrap(), original.as_bytes());
    }

    #[test]
    fn failure_while_writing_discards_the_staged_bytes_and_keeps_the_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("settings.json");
        fs::write(&target, "old bytes").unwrap();
        replace(
            &File::open(dir.path()).unwrap(),
            "settings.json",
            None,
            |staged| {
                staged.write_all(b"partial")?;
                Err(io::Error::other("disk full"))
            },
        )
        .unwrap_err();
        assert_eq!(fs::read(&target).unwrap(), b"old bytes");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
