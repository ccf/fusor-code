//! Local skill and command discovery. Only headers and applicable descriptions are read here.
//! Callers check the current read policy again before loading an individual file,
//! and scan all metadata and text before use, storage or display.

pub(crate) mod header;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::instructions::{Located, Shut, locate, normalize};
use crate::rules::{RuleGlobs, split_frontmatter};
use crate::{
    ConfigPaths, FOLDER_SETTINGS_CAP, MAX_INSTRUCTION_BYTES, MergedSettings, ParseReport, ReadFs,
    Scope, TrustState,
};
use header::Header;

/// These names belong to the chat, even when a particular command is unavailable.
pub const RESERVED: &[&str] = &[
    "help",
    "model",
    "effort",
    "permissions",
    "cost",
    "stats",
    "status",
    "sidekick",
    "land",
    "clear",
    "resume",
    "compact",
    "sandbox",
    "quit",
    "exit",
    "extensions",
];

/// How many folders deep a command or role file can be.
const FILE_DEPTH: usize = 8;
const MAX_NAME: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A `skills/<name>/SKILL.md`, with its supporting files.
    Skill,
    /// A single file in `commands/`.
    Command,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Command => "command",
        }
    }
}

/// The selected header. Source and version together identify the resolved
/// directory, declaration and fallback description. A shell substitution has
/// a separate hash that covers the body, see [`Skill::shell_approval`].
#[derive(Clone)]
pub struct Skill {
    pub kind: Kind,
    pub name: String,
    pub source: PathBuf,
    pub scope: Scope,
    pub description: String,
    pub version: String,
    /// What runs without a question while it is active, as the file writes it.
    pub allowed_tools: Vec<String>,
    /// Managed settings keep allow rules to themselves, so that list grants nothing.
    pub list_ignored: bool,
    pub disallowed_tools: Vec<String>,
    pub arguments: Vec<String>,
    pub argument_hint: Option<String>,
    pub user_invocable: bool,
    pub model_invocable: bool,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: Option<String>,
    /// The skill's own folder, or the `commands` folder, as written and resolved.
    root: PathBuf,
    directory: PathBuf,
    /// The declaration, relative to `root`.
    file: PathBuf,
    project: Option<PathBuf>,
}

impl Skill {
    /// Resolve again after the policy check. Neither a changed directory nor a
    /// changed declaration can supply a body under a previous set of restrictions.
    pub fn body(&self, fs: &dyn ReadFs) -> Result<String, String> {
        let path = self.resolve(fs, &self.file)?;
        let bytes = fs
            .read_bounded(&path, MAX_INSTRUCTION_BYTES as u64)
            .map_err(|e| e.to_string())?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "skill is not UTF-8")?;
        if Header::read(bytes.as_slice(), self.kind, &self.root, &self.directory)?.version
            != self.version
        {
            return Err(format!(
                "{} header changed, refresh before using it",
                self.kind.name()
            ));
        }
        Ok(split_frontmatter(text.trim_start_matches('\u{feff}'))
            .1
            .to_owned())
    }

    /// Resolve a reference without reading it. Return its spelling so that the
    /// ordinary read policy sees both the original path and any resolved links.
    pub fn support_path(&self, fs: &dyn ReadFs, relative: &Path) -> Result<PathBuf, String> {
        if self.kind == Kind::Command {
            return Err("a command has no supporting files".into());
        }
        if relative.file_name().is_none()
            || relative
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
        {
            return Err("expected a file relative to the skill directory".into());
        }
        let path = self.resolve(fs, relative)?;
        let declaration = self.resolve(fs, &self.file)?;
        if path == declaration {
            return Err("the skill declaration is not a supporting file".into());
        }
        Ok(self.root.join(relative))
    }

    /// What an approval of `command`, a shell substitution in `body`, covers: the project,
    /// the file with its whole declaration and body, and the command as the file has it.
    /// Arguments are left out. They are only ever quoted words, and the permission rules
    /// judge the command with them each time. `None` for a file that is the person's own.
    pub fn shell_approval(&self, project: &Path, body: &str, command: &str) -> Option<String> {
        if !self.scope.is_repo() {
            return None;
        }
        let mut digest = Sha256::new();
        for part in [
            project.as_os_str().as_encoded_bytes(),
            self.source.as_os_str().as_encoded_bytes(),
            self.version.as_bytes(),
            body.as_bytes(),
            command.as_bytes(),
        ] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part);
        }
        let digest = digest.finalize();
        Some(digest.iter().map(|b| format!("{b:02x}")).collect())
    }

    fn resolve(&self, fs: &dyn ReadFs, relative: &Path) -> Result<PathBuf, String> {
        let real = within(fs, &self.directory, relative)
            .ok_or("missing file or path outside the skill directory")?;
        if fs.canonicalize(&self.root).ok().as_ref() != Some(&self.directory)
            || self
                .project
                .as_ref()
                .is_some_and(|root| !same_project(fs, root, &real))
        {
            return Err("skill directory changed or file leaves its boundary".into());
        }
        Ok(real)
    }
}

/// Follow each link from a pinned directory. A final canonical path alone
/// would miss a link that takes the reader out of the skill and back in.
pub(crate) fn within(fs: &dyn ReadFs, base: &Path, relative: &Path) -> Option<PathBuf> {
    let mut at = base.to_owned();
    let mut remaining = relative.to_owned();
    'resolve: for _ in 0..=40 {
        let mut parts = remaining.components();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => continue,
                Component::ParentDir if at != base => {
                    at.pop();
                }
                Component::Normal(name) => {
                    let path = at.join(name);
                    if let Some(target) = fs.read_link(&path).ok()? {
                        let tail = if target.is_absolute() {
                            at = base.to_owned();
                            target.strip_prefix(base).ok()?
                        } else {
                            &target
                        };
                        remaining = tail.join(parts.as_path());
                        continue 'resolve;
                    }
                    at = path;
                }
                _ => return None,
            }
        }
        let real = fs.canonicalize(&at).ok()?;
        return real.starts_with(base).then_some(real);
    }
    None
}

impl MergedSettings {
    pub fn skill_enabled(&self, name: &str) -> bool {
        enabled(&self.value, SKILLS, name)
    }

    /// A personal off switch cannot be overridden by a repository.
    pub fn skill_shell(&self) -> bool {
        self.skill_shell_off().is_none()
    }

    /// Whether only managed files may bring allow rules.
    fn managed_rules_only(&self) -> bool {
        let only = self.value.get("allowManagedPermissionRulesOnly");
        only.is_some_and(|v| v != false)
    }

    /// The setting that turns shell substitutions off.
    fn skill_shell_off(&self) -> Option<&'static str> {
        let off = |v: &Value| v != false;
        if !shell_switch(&self.value) {
            Some(SKILL_SHELL_OFF)
        } else if self
            .value
            .get("disableSkillShellExecution")
            .is_some_and(off)
        {
            Some("disableSkillShellExecution in Claude Code settings")
        } else {
            None
        }
    }
}

const SKILL_SHELL_OFF: &str = "extensions.skillShell in your settings";

fn shell_switch(settings: &Value) -> bool {
    settings
        .pointer("/extensions/skillShell")
        .is_none_or(|v| v == true)
}

/// The settings object with the personal switch of each skill.
const SKILLS: &str = "skills";

/// Whether `<kind>.<name>.enabled` leaves an entry on.
pub(crate) fn enabled(settings: &Value, kind: &str, name: &str) -> bool {
    settings.get(kind).is_none_or(|entries| {
        entries.is_object()
            && entries.get(name).is_none_or(|entry| {
                entry.is_object() && entry.get("enabled").is_none_or(|flag| flag == true)
            })
    })
}

/// The names of a kind turned off, `None` when that cannot be told.
pub(crate) fn disabled_names(settings: &Value, kind: &str) -> Option<BTreeSet<String>> {
    let Some(entries) = settings.get(kind) else {
        return Some(BTreeSet::new());
    };
    Some(
        entries
            .as_object()?
            .keys()
            .filter(|name| !enabled(settings, kind, name))
            .cloned()
            .collect(),
    )
}

/// A missing settings file means defaults. A file we can no longer interpret
/// could contain new disables, so withhold everything until the file is fixed.
pub(crate) fn personal_settings(fs: &dyn ReadFs, paths: &ConfigPaths) -> Option<Value> {
    let file = paths.fusor_dir.join("settings.json");
    // Like launch, allow personal settings to live in a dotfiles directory.
    // Still reject any link that passes through the checkout.
    let real = match locate(fs, &file, None) {
        Located::Found(real) => real,
        Located::Missing => return Some(Value::Null),
        Located::Skipped(_) => return None,
    };
    if Shut::new(paths, fs).is_some_and(|shut| shut.holds(Scope::User, fs, &file, &real).is_some())
    {
        return None;
    }
    let bytes = fs.read_bounded(&real, FOLDER_SETTINGS_CAP).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
}

/// Keep enough of a declaration to reserve its place even if it disappears.
/// Older sessions saved only the version beside each source path.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum SkillPin {
    Declaration {
        version: String,
        scope: Scope,
        paths: Option<Vec<String>>,
        /// The name of a command, which its path alone cannot tell from a skill's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    Version(String),
}

impl SkillPin {
    /// A missing source without safe patterns must block fallback on all
    /// paths. An unchanged source still has its own verified patterns.
    pub fn omit_unsafe_patterns(&mut self, safe: impl Fn(&str) -> bool) {
        if let Self::Declaration { paths, .. } = self
            && paths.as_ref().is_some_and(|ps| ps.iter().any(|p| !safe(p)))
        {
            *paths = None;
        }
    }
}

#[derive(Clone)]
struct Candidate {
    kind: Kind,
    name: String,
    source: PathBuf,
    /// The `skills` or `commands` folder it was found in.
    root: PathBuf,
    scope: Scope,
    base: PathBuf,
    filter: Option<(Vec<String>, RuleGlobs)>,
    // Retain a broken or disabled winner's place in precedence.
    skill: Option<Skill>,
}

impl Candidate {
    fn set_filter(&mut self, patterns: Vec<String>) -> Result<(), String> {
        let mut report = ParseReport::default();
        let filter = RuleGlobs::new(&patterns, &self.base, &self.source, &mut report);
        if !report.is_empty() {
            return Err("invalid skill paths pattern".into());
        }
        self.filter = Some((patterns, filter));
        Ok(())
    }

    fn rank(&self) -> (u8, Reverse<usize>, bool, bool) {
        let group = if self.scope == Scope::Managed {
            0
        } else if self.scope.is_repo() {
            2
        } else {
            1
        };
        (
            group,
            Reverse(self.base.components().count()),
            !self.scope.is_fusor_layer(),
            self.kind == Kind::Command,
        )
    }

    fn covers(&self, path: Option<&Path>) -> bool {
        !self.scope.is_repo() || path.is_some_and(|p| p.starts_with(&self.base))
    }

    fn applies(&self, path: Option<&Path>) -> bool {
        self.covers(path)
            && self
                .filter
                .as_ref()
                .is_none_or(|(_, g)| path.is_some_and(|p| g.matches(p)))
    }
}

/// What became of one definition, for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    On,
    /// Turned off by name in the personal settings.
    Off,
    /// The definition of the same name that is used instead.
    Overridden(PathBuf),
    /// It belongs to another folder of the project.
    Elsewhere,
    Skipped(String),
}

/// A definition with its place among the others.
pub struct Listed<'a> {
    pub kind: Kind,
    pub name: String,
    pub source: PathBuf,
    pub scope: Option<Scope>,
    pub state: State,
    /// Its header, if that could be read.
    pub skill: Option<&'a Skill>,
}

pub type HeaderCheck = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// What a task asks of the session's skills and commands.
pub struct TaskView<'a> {
    /// The task's folder and project. The home folders are the session's.
    pub paths: ConfigPaths,
    pub can_read: HeaderCheck,
    /// The names in its brief.
    pub names: &'a [String],
    /// The files in its brief, in order.
    pub files: &'a [PathBuf],
}

/// A session's discovered declarations. New entries in an already visited
/// directory wait for an explicit refresh.
#[derive(Clone)]
pub struct SkillCatalog {
    paths: ConfigPaths,
    /// The session's own paths. A task can work in a copy of the project.
    live: ConfigPaths,
    trusted: bool,
    project: Option<Shut>,
    can_read: HeaderCheck,
    visited: BTreeSet<PathBuf>,
    touched: Vec<PathBuf>,
    current: Option<PathBuf>,
    candidates: Vec<Candidate>,
    winners: BTreeMap<String, usize>,
    diagnostics: Vec<(PathBuf, String)>,
    conflicts: usize,
    disabled: BTreeSet<String>,
    unavailable: bool,
    /// The setting that turned shell substitutions off at launch.
    shell_off: Option<&'static str>,
    managed_rules_only: bool,
    /// Names of files that the session has not taken up, until a refresh.
    added: BTreeSet<String>,
    /// For a task, the only commands to read. A command is never offered for its files.
    wanted: Option<BTreeSet<String>>,
}

impl SkillCatalog {
    pub fn new(
        paths: &ConfigPaths,
        fs: &dyn ReadFs,
        trust: TrustState,
        settings: &MergedSettings,
        can_read: HeaderCheck,
    ) -> Self {
        let mut catalog = Self {
            paths: paths.clone(),
            live: paths.clone(),
            trusted: trust == TrustState::Trusted,
            project: Shut::new(paths, fs),
            can_read,
            visited: BTreeSet::new(),
            touched: Vec::new(),
            current: None,
            candidates: Vec::new(),
            winners: BTreeMap::new(),
            diagnostics: Vec::new(),
            conflicts: 0,
            disabled: BTreeSet::new(),
            unavailable: false,
            shell_off: settings.skill_shell_off(),
            managed_rules_only: settings.managed_rules_only(),
            added: BTreeSet::new(),
            wanted: None,
        };
        catalog.load(fs, disabled_names(&settings.value, SKILLS));
        catalog
    }

    /// The entries one task can use, and why each other name in its brief cannot be one:
    /// those the brief names, and the skills whose `paths` match its files. Trust and
    /// switches are this session's as they are now. The files are read afresh, through `fs`
    /// at the task's paths. One that is new since the session looked in its folder waits for
    /// a refresh here too.
    pub fn for_task(&self, fs: &dyn ReadFs, view: TaskView) -> (Self, Vec<(String, String)>) {
        let mut task = Self {
            paths: view.paths,
            live: self.live.clone(),
            trusted: self.trusted,
            // A checkout's files are no more the person's own for being read from a copy.
            project: self.project.clone(),
            can_read: view.can_read,
            visited: BTreeSet::new(),
            touched: Vec::new(),
            current: None,
            candidates: Vec::new(),
            winners: BTreeMap::new(),
            diagnostics: Vec::new(),
            conflicts: 0,
            disabled: BTreeSet::new(),
            unavailable: false,
            shell_off: self.shell_off,
            managed_rules_only: self.managed_rules_only,
            added: BTreeSet::new(),
            wanted: Some(view.names.iter().cloned().collect()),
        };
        task.load(fs, self.disabled_names(fs));
        let root = task.paths.project_root.clone();
        let files = view.files.iter().map(|file| {
            let file = file.strip_prefix(&self.live.project_root).unwrap_or(file);
            normalize(&root.join(file))
        });
        let mut places: Vec<_> = files.filter(|p| same_project(fs, &root, p)).collect();
        if task.trusted {
            for place in &places {
                let dir = if fs.is_dir(place) {
                    Some(place.as_path())
                } else {
                    place.parent()
                };
                if let Some(dir) = dir {
                    task.walk(fs, dir);
                }
            }
        }
        task.drop_new(self);
        let mut chosen = BTreeMap::new();
        for place in &places {
            for (i, c) in task.candidates.iter().enumerate() {
                if c.filter.is_some()
                    && c.applies(Some(place))
                    && c.skill.as_ref().is_some_and(|s| s.model_invocable)
                    && task.best(&c.name, &|c| c.applies(Some(place))) == Some(i)
                {
                    chosen.entry(c.name.clone()).or_insert(i);
                }
            }
        }
        // The folder a task starts in comes after the files it is for.
        places.push(task.paths.cwd.clone());
        let mut refused = Vec::new();
        for name in view.names {
            match task.named(name, &places) {
                Ok(i) => {
                    chosen.insert(name.clone(), i);
                }
                Err(why) => refused.push((name.clone(), why)),
            }
        }
        let all = std::mem::take(&mut task.candidates);
        task.winners.clear();
        for (at, (name, i)) in chosen.into_iter().enumerate() {
            task.candidates.push(all[i].clone());
            task.winners.insert(name, at);
        }
        task.diagnostics.clear();
        task.conflicts = 0;
        (task, refused)
    }

    /// Leave out the files that `session` would have found where it looked, and did not.
    fn drop_new(&mut self, session: &Self) {
        let (root, live) = (&self.paths.project_root, &session.live.project_root);
        let at = |p: &Path| p.strip_prefix(root).map_or(p.to_owned(), |r| live.join(r));
        let known: BTreeSet<_> = session.candidates.iter().map(|c| &c.source).collect();
        let (kept, new) = std::mem::take(&mut self.candidates)
            .into_iter()
            .partition::<Vec<_>, _>(|c| {
                known.contains(&at(&c.source))
                    || (c.scope.is_repo() && !session.visited.contains(&at(&c.base)))
            });
        self.candidates = kept;
        self.added = new.into_iter().map(|c| c.name).collect();
    }

    /// Take an entry away from a task.
    pub fn withhold(&mut self, name: &str) {
        if let Some(i) = self.winners.remove(name) {
            self.candidates[i].skill = None;
        }
    }

    /// The definition that a brief's `name` means: the nearest to the first of `places`
    /// where it applies, else one whose `paths` match none of them.
    fn named(&self, name: &str, places: &[PathBuf]) -> Result<usize, String> {
        let first = |fits: &dyn Fn(&Candidate, &Path) -> bool| {
            places
                .iter()
                .find_map(|p| self.best(name, &|c| fits(c, p.as_path())))
        };
        let found = first(&|c, p| c.applies(Some(p))).or_else(|| first(&|c, p| c.covers(Some(p))));
        let Some(i) = found else {
            return Err(if RESERVED.contains(&name) {
                "it is a built-in chat command".into()
            } else if self.candidates.iter().any(|c| c.name == name) {
                "two files define it at the same level".into()
            } else if self.added.contains(name) {
                self.added_since(name)
            } else {
                "nothing at the project root or beside the brief's files has that name".into()
            });
        };
        let c = &self.candidates[i];
        match &c.skill {
            None => Err(self.why_not(c)),
            Some(s) if !s.model_invocable => Err(format!(
                "only the person can use this {}, its file says disable-model-invocation: true",
                s.kind.name()
            )),
            Some(_) => Ok(i),
        }
    }

    pub fn paths(&self) -> &ConfigPaths {
        &self.paths
    }

    pub fn trusted(&self) -> bool {
        self.trusted
    }

    pub fn touched(&self) -> &[PathBuf] {
        &self.touched
    }

    pub fn visited(&self) -> &BTreeSet<PathBuf> {
        &self.visited
    }

    pub fn diagnostics(&self) -> &[(PathBuf, String)] {
        &self.diagnostics
    }

    pub fn all(&self) -> impl Iterator<Item = &Skill> {
        self.winners
            .values()
            .filter_map(|&i| self.candidates[i].skill.as_ref())
    }

    pub fn eligible(&self) -> impl Iterator<Item = &Skill> {
        self.all().filter(|s| s.model_invocable)
    }

    /// The session's project, which a task can have a copy of.
    pub fn live_root(&self) -> &Path {
        &self.live.project_root
    }

    /// [`Skill::shell_approval`] under the names of the session's own project. A task's copy
    /// with the same text shares the approval, and one with other text needs its own.
    pub fn shell_approval(&self, skill: &Skill, body: &str, command: &str) -> Option<String> {
        let mut skill = skill.clone();
        if let Ok(file) = skill.source.strip_prefix(&self.paths.project_root) {
            skill.source = self.live.project_root.join(file);
        }
        skill.shell_approval(&self.live.project_root, body, command)
    }

    /// Include discovered skills whose path filters do not yet match.
    pub fn has_model_skills(&self) -> bool {
        self.candidates
            .iter()
            .any(|c| c.skill.as_ref().is_some_and(|s| s.model_invocable))
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.candidates[*self.winners.get(name)?]
            .skill
            .as_ref()
            .filter(|s| s.model_invocable)
    }

    /// A previously invoked definition can still supply its supporting files after
    /// a path change selects another winner. Never substitute a different version.
    pub fn by_source(&self, source: &Path, version: &str) -> Option<&Skill> {
        self.candidates
            .iter()
            .filter_map(|c| c.skill.as_ref())
            .find(|s| s.source == source && s.version == version)
    }

    /// The definition a name typed by the person means, or why it cannot run. `None` for a
    /// name that nothing here has.
    pub fn typed(&self, name: &str) -> Option<Result<&Skill, String>> {
        let named = |c: &&Candidate| c.name == name;
        let Some(i) = self.typed_winner(name) else {
            return self
                .candidates
                .iter()
                .find(named)
                .map(|c| self.why_not(c))
                .or_else(|| self.added.contains(name).then(|| self.added_since(name)))
                .map(Err);
        };
        let c = &self.candidates[i];
        Some(match &c.skill {
            None => Err(self.why_not(c)),
            Some(s) if !s.user_invocable => Err(format!(
                "only the lead can use this {}, its file says user-invocable: false",
                s.kind.name()
            )),
            Some(s) => Ok(s),
        })
    }

    /// The names a person can type, in order.
    pub fn typable(&self) -> impl Iterator<Item = &Skill> {
        let names: BTreeSet<_> = self.candidates.iter().map(|c| c.name.as_str()).collect();
        names.into_iter().filter_map(|n| self.typed(n)?.ok())
    }

    /// The lead's choice comes first, so that both mean the same definition. A person can
    /// also name one whose `paths` match nothing yet, and the lead's last file can be
    /// outside the project, which hides the project's own from the lead alone.
    fn typed_winner(&self, name: &str) -> Option<usize> {
        if let Some(&i) = self.winners.get(name) {
            return Some(i);
        }
        let current = self.current.as_deref();
        let cwd = Some(self.paths.cwd.as_path());
        self.best(name, &|c| c.applies(cwd))
            .or_else(|| self.best(name, &|c| c.covers(current)))
            .or_else(|| self.best(name, &|c| c.covers(cwd)))
    }

    /// The first in precedence of those with this name that fit, unless two tie.
    fn best(&self, name: &str, fits: &dyn Fn(&Candidate) -> bool) -> Option<usize> {
        let found = self.candidates.iter().enumerate();
        let mut best: Option<(usize, bool)> = None;
        for (i, c) in found.filter(|(_, c)| c.name == name && fits(c)) {
            best = match best {
                Some((b, _)) if self.candidates[b].rank() < c.rank() => best,
                Some((b, _)) if self.candidates[b].rank() == c.rank() => Some((b, true)),
                _ => Some((i, false)),
            };
        }
        best.filter(|(_, tied)| !tied).map(|(i, _)| i)
    }

    fn added_since(&self, name: &str) -> String {
        if self.disabled.contains(name) {
            return "it is turned off".into();
        }
        // A task's own copy can hold a file that was never in the session's folder.
        if self.paths.project_root != self.live.project_root {
            return "the session's folder did not have it at the start. If it is there now, press r \
                    in /extensions in a chat and send a message there, or start a new session"
                .into();
        }
        "it was added after this session started. Press r in /extensions in a chat and \
         send a message there to use it, or start a new session"
            .into()
    }

    fn why_not(&self, c: &Candidate) -> String {
        if self.disabled.contains(&c.name) {
            return "it is turned off".into();
        }
        self.reason(&c.source)
            .unwrap_or_else(|| "it belongs to another folder of the project".into())
    }

    fn reason(&self, source: &Path) -> Option<String> {
        let found = self.diagnostics.iter().find(|(p, _)| p == source);
        found.map(|(_, why)| why.clone())
    }

    /// Every definition found, with what became of it, and every skipped file or folder.
    pub fn listing(&self) -> Vec<Listed<'_>> {
        let mut out: Vec<_> = self
            .candidates
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let winner = self.typed_winner(&c.name);
                let state = if self.disabled.contains(&c.name) {
                    State::Off
                } else if c.skill.is_none() {
                    let why = self.reason(&c.source);
                    State::Skipped(why.unwrap_or_else(|| "changed or missing".into()))
                } else if winner == Some(i) {
                    State::On
                } else if let Some(w) = winner.filter(|_| {
                    c.covers(self.current.as_deref()) || c.covers(Some(&self.paths.cwd))
                }) {
                    State::Overridden(self.candidates[w].source.clone())
                } else {
                    match self.reason(&c.source) {
                        Some(why) if why.starts_with("ambiguous") => State::Skipped(why),
                        _ => State::Elsewhere,
                    }
                };
                Listed {
                    kind: c.kind,
                    name: c.name.clone(),
                    source: c.source.clone(),
                    scope: Some(c.scope),
                    state,
                    skill: c.skill.as_ref(),
                }
            })
            .collect();
        for (source, why) in &self.diagnostics {
            if self.candidates.iter().any(|c| c.source == *source) {
                continue;
            }
            let skill = source.file_name() == Some("SKILL.md".as_ref());
            let named = if skill { source.parent() } else { None }.unwrap_or(source);
            out.push(Listed {
                kind: if skill { Kind::Skill } else { Kind::Command },
                name: named
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                source: source.clone(),
                scope: None,
                state: State::Skipped(why.clone()),
                skill: None,
            });
        }
        out.sort_by(|a, b| (&a.name, &a.source).cmp(&(&b.name, &b.source)));
        out
    }

    /// Recheck personal disables before search or dispatch without admitting new entries.
    pub fn disabled(&self, fs: &dyn ReadFs, name: &str) -> bool {
        self.disabled_names(fs)
            .is_none_or(|names| names.contains(name))
    }

    pub fn disabled_names(&self, fs: &dyn ReadFs) -> Option<BTreeSet<String>> {
        if self.unavailable {
            return None;
        }
        let mut names = disabled_names(&personal_settings(fs, &self.live)?, SKILLS)?;
        names.extend(self.disabled.iter().cloned());
        Some(names)
    }

    /// The setting that keeps shell substitutions from running, if any. Like a disable, the
    /// personal switch counts as soon as it is saved.
    pub fn shell_off(&self, fs: &dyn ReadFs) -> Option<&'static str> {
        self.shell_off.or_else(|| {
            personal_settings(fs, &self.live)
                .is_none_or(|s| !shell_switch(&s))
                .then_some(SKILL_SHELL_OFF)
        })
    }

    pub fn refresh(&mut self, fs: &dyn ReadFs) {
        let settings = personal_settings(fs, &self.live);
        self.load(fs, settings.and_then(|s| disabled_names(&s, SKILLS)));
    }

    /// Take up personal switches that changed, reading only the entries they name. New
    /// and changed files still wait for a refresh.
    pub fn apply_switches(&mut self, fs: &dyn ReadFs) {
        let names = personal_settings(fs, &self.live).and_then(|s| disabled_names(&s, SKILLS));
        let Some(names) = names.filter(|_| !self.unavailable) else {
            return self.refresh(fs);
        };
        let before = std::mem::replace(&mut self.disabled, names);
        let changed: BTreeSet<_> = before.symmetric_difference(&self.disabled).collect();
        let at: Vec<_> = (0..self.candidates.len())
            .filter(|&i| changed.contains(&self.candidates[i].name))
            .collect();
        self.clear_conflicts();
        for i in at {
            let mut c = self.candidates[i].clone();
            c.skill = None;
            c.filter = None;
            self.diagnostics.retain(|(p, _)| *p != c.source);
            self.examine(fs, &mut c);
            self.candidates[i] = c;
        }
        self.choose_at(fs);
    }

    /// Read a candidate's header, or say why it stays unavailable.
    fn examine(&mut self, fs: &dyn ReadFs, c: &mut Candidate) {
        match self.read(fs, c) {
            Ok(skill) => c.skill = Some(skill),
            Err(why) => self.diagnostics.push((c.source.clone(), why)),
        }
    }

    pub fn touch(&mut self, fs: &dyn ReadFs, path: &Path) {
        // A touch outside the project leaves the previous subtree. The walk
        // still starts at the project root and never probes outside it.
        let path = normalize(&self.paths.cwd.join(path));
        if self.touched.last() == Some(&path) {
            return;
        }
        self.touched.retain(|old| old != &path);
        self.touched.push(path.clone());
        self.clear_conflicts();
        if self.trusted
            && let Some(dir) = path.parent()
        {
            self.walk(fs, dir);
        }
        self.choose_at(fs);
    }

    /// Include inactive path-scoped candidates and unavailable winners. An empty
    /// version is a tombstone and must never become a usable definition on resume.
    pub fn pins(&self) -> Vec<(PathBuf, SkillPin)> {
        self.candidates
            .iter()
            .map(|c| {
                (
                    c.source.clone(),
                    SkillPin::Declaration {
                        version: c
                            .skill
                            .as_ref()
                            .map(|s| s.version.clone())
                            .unwrap_or_default(),
                        scope: c.scope,
                        paths: c.filter.as_ref().map(|(patterns, _)| patterns.clone()),
                        command: (c.kind == Kind::Command).then(|| c.name.clone()),
                    },
                )
            })
            .collect()
    }

    /// Recheck the original discovery walk before deciding which pins are
    /// missing. Only a file touch or the current cwd selects the active subtree.
    pub fn restore_pins(
        &mut self,
        fs: &dyn ReadFs,
        visited: &[PathBuf],
        pins: &[(PathBuf, SkillPin)],
    ) {
        if self.trusted {
            self.clear_conflicts();
            for dir in visited {
                self.walk(fs, &normalize(dir));
            }
            if visited.is_empty() {
                // Older snapshots recorded only file touches and declarations.
                // A nested project pin also tells us its directory was scanned.
                for (source, _) in pins {
                    if let Some(config) = source.ancestors().nth(3)
                        && self.legacy_scope(config).is_repo()
                        && let Some(dir) = config.parent()
                        && !self.visited.contains(dir)
                    {
                        self.walk(fs, &normalize(dir));
                    }
                }
            }
        }
        self.retain_pins(pins);
    }

    pub fn retain_pins(&mut self, pins: &[(PathBuf, SkillPin)]) {
        self.clear_conflicts();
        let mut found: BTreeMap<_, _> = self
            .candidates
            .drain(..)
            .map(|c| ((c.scope, c.source.clone()), c))
            .collect();
        for (source, pin) in pins {
            let command = match pin {
                SkillPin::Declaration { command, .. } => command.as_deref(),
                SkillPin::Version(_) => None,
            };
            let folder = source.parent().and_then(Path::file_name);
            let Some(name) = command.or_else(|| folder.and_then(|s| s.to_str())) else {
                continue;
            };
            // Each part of a command's name is a folder or the file itself.
            let depth = command.map_or(2, |name| name.split(':').count());
            let mut above = source.ancestors().skip(depth);
            let (Some(root), Some(config)) = (above.next(), above.next()) else {
                continue;
            };
            let (version, scope, paths) = match pin {
                SkillPin::Declaration {
                    version,
                    scope,
                    paths,
                    ..
                } => (version, *scope, paths.as_ref()),
                SkillPin::Version(version) => (version, self.legacy_scope(config), None),
            };
            if let Some(c) = found.remove(&(scope, source.clone()))
                && c.skill.as_ref().is_some_and(|s| s.version == *version)
            {
                self.candidates.push(c);
                continue;
            }
            // A missing or changed candidate competes at its original rank
            // and only where the original declaration would have applied.
            let mut absent = Candidate {
                kind: match command {
                    Some(_) => Kind::Command,
                    None => Kind::Skill,
                },
                name: name.to_owned(),
                source: source.clone(),
                root: root.to_owned(),
                scope,
                base: if scope.is_repo() {
                    config.parent().unwrap_or(config).to_owned()
                } else {
                    self.paths.project_root.clone()
                },
                filter: None,
                skill: None,
            };
            if let Some(patterns) = paths {
                // An invalid saved pattern leaves the name blocked everywhere.
                let _ = absent.set_filter(patterns.clone());
            }
            self.candidates.push(absent);
        }
        self.added = found.into_values().map(|c| c.name).collect();
        self.choose();
    }

    fn legacy_scope(&self, config: &Path) -> Scope {
        if config == self.paths.fusor_dir {
            Scope::FusorUser
        } else if config == self.paths.claude_dir {
            Scope::User
        } else if config.starts_with(&self.paths.project_root) && config.ends_with(".fusor") {
            Scope::FusorProject
        } else if config.starts_with(&self.paths.project_root) && config.ends_with(".claude") {
            Scope::Project
        } else {
            Scope::Managed
        }
    }

    /// `off`: the names turned off, `None` when that cannot be told.
    fn load(&mut self, fs: &dyn ReadFs, off: Option<BTreeSet<String>>) {
        let visited = std::mem::take(&mut self.visited);
        self.candidates.clear();
        self.added.clear();
        self.diagnostics.clear();
        self.conflicts = 0;
        self.unavailable = off.is_none();
        self.disabled = off.unwrap_or_default();
        if self.unavailable {
            self.diagnostics.push((
                self.paths.fusor_dir.join("settings.json"),
                "cannot determine skill disables".into(),
            ));
        }
        let paths = self.paths.clone();
        if let Some(dir) = &paths.managed_dir {
            self.scan(fs, dir, &paths.project_root, Scope::Managed);
        }
        self.scan(fs, &paths.fusor_dir, &paths.project_root, Scope::FusorUser);
        self.scan(fs, &paths.claude_dir, &paths.project_root, Scope::User);
        if self.trusted {
            self.walk(fs, &paths.cwd);
            for dir in visited {
                self.walk(fs, &dir);
            }
            for path in self.touched.clone() {
                if let Some(dir) = path.parent() {
                    self.walk(fs, dir);
                }
            }
        }
        self.choose_at(fs);
    }

    fn walk(&mut self, fs: &dyn ReadFs, dir: &Path) {
        let root = self.paths.project_root.clone();
        let Ok(relative) = dir.strip_prefix(&root) else {
            return;
        };
        let mut at = root.clone();
        for step in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(step) = step {
                at.push(step);
                if fs.exists(&at.join(".git"))
                    || !matches!(locate(fs, &at, Some(&root)), Located::Found(_))
                {
                    break;
                }
            }
            if self.visited.insert(at.clone()) {
                // Skills can sit beside the code they are for. Commands are the project's.
                self.scan(fs, &at.join(".fusor"), &at, Scope::FusorProject);
                self.scan(fs, &at.join(".claude"), &at, Scope::Project);
            }
        }
    }

    fn bounds(&self) -> Bounds<'_> {
        Bounds {
            root: &self.paths.project_root,
            trusted: self.trusted,
            project: self.project.as_ref(),
        }
    }

    /// The `skills` or `commands` folder of a configuration folder, as written and resolved.
    fn open(
        &mut self,
        fs: &dyn ReadFs,
        config: &Path,
        folder: &str,
        scope: Scope,
    ) -> Option<(PathBuf, PathBuf)> {
        let dir = config.join(folder);
        match self.bounds().open(fs, config, folder, scope) {
            Ok(real) => Some((dir, real?)),
            Err(why) => {
                self.diagnostics.push((dir, why));
                None
            }
        }
    }

    fn scan(&mut self, fs: &dyn ReadFs, config: &Path, base: &Path, scope: Scope) {
        self.scan_skills(fs, config, base, scope);
        if !scope.is_repo() || base == self.paths.project_root {
            self.scan_commands(fs, config, base, scope);
        }
    }

    fn scan_skills(&mut self, fs: &dyn ReadFs, config: &Path, base: &Path, scope: Scope) {
        let Some((dir, real)) = self.open(fs, config, "skills", scope) else {
            return;
        };
        let entries = match entries(fs, &real) {
            Ok(entries) => entries,
            Err(why) => return self.diagnostics.push((dir, why)),
        };
        for entry in entries {
            let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if matches!(name, "synced" | "anthropic-skills") {
                continue;
            }
            let folder = dir.join(name);
            // A dangling directory link is a broken definition. Keep its place
            // without probing through a link to an unrelated project.
            if !matches!(fs.read_link(&folder), Ok(Some(_))) && !fs.is_dir(&folder) {
                continue;
            }
            let source = folder.join("SKILL.md");
            self.admit(fs, Kind::Skill, name, source, &dir, base, scope);
        }
    }

    /// Folders become parts of the name, so `review/links.md` is `review:links`.
    fn scan_commands(&mut self, fs: &dyn ReadFs, config: &Path, base: &Path, scope: Scope) {
        let Some((dir, real)) = self.open(fs, config, "commands", scope) else {
            return;
        };
        for (relative, found) in markdown_files(fs, &real) {
            let source = dir.join(&relative);
            if let Err(why) = found {
                self.diagnostics.push((source, why));
                continue;
            }
            let Some(name) = relative.to_str().and_then(|s| s.strip_suffix(".md")) else {
                continue;
            };
            // The separator cannot also be part of a file's own name.
            if name.contains(':') {
                let why = "invalid command name";
                self.diagnostics.push((source, why.into()));
                continue;
            }
            let name = name.replace('/', ":");
            self.admit(fs, Kind::Command, &name, source, &dir, base, scope);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn admit(
        &mut self,
        fs: &dyn ReadFs,
        kind: Kind,
        name: &str,
        source: PathBuf,
        root: &Path,
        base: &Path,
        scope: Scope,
    ) {
        if RESERVED.contains(&name) {
            let why = format!("/{name} is a built-in command, which always wins; rename this one");
            self.diagnostics.push((source, why));
            return;
        }
        let valid = |part: &str| {
            !part.is_empty()
                && part.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'_')
                        // Some tools write names such as plan.review for their commands.
                        || (b == b'.' && i > 0 && kind == Kind::Command)
                })
        };
        if name.len() > MAX_NAME || !name.split(':').all(valid) {
            let why = format!("invalid {} name", kind.name());
            self.diagnostics.push((source, why));
            return;
        }
        let mut candidate = Candidate {
            kind,
            name: name.to_owned(),
            source,
            root: root.to_owned(),
            scope,
            base: base.to_owned(),
            filter: None,
            skill: None,
        };
        // One that is not wanted keeps its place in precedence.
        let wanted = (self.wanted.as_ref()).is_none_or(|w| kind == Kind::Skill || w.contains(name));
        if wanted {
            self.examine(fs, &mut candidate);
        }
        self.candidates.push(candidate);
    }

    fn read(&mut self, fs: &dyn ReadFs, c: &mut Candidate) -> Result<Skill, String> {
        if self.unavailable || self.disabled.contains(&c.name) {
            return Err("turned off in settings".into());
        }
        let source = &c.source;
        // A skill's files stay in its own folder, a command's in the commands folder.
        let root = match c.kind {
            Kind::Skill => source.parent().ok_or("missing skill directory")?,
            Kind::Command => c.root.as_path(),
        };
        let file = source
            .strip_prefix(root)
            .map_err(|_| "missing declaration")?
            .to_owned();
        let Located::Found(directory) = locate(fs, root, Some(&c.root)) else {
            return Err(format!("{} directory escapes its scope", c.kind.name()));
        };
        let Some(real) = within(fs, &directory, &file) else {
            return Err(match c.kind {
                Kind::Skill => "missing SKILL.md or path outside the skill directory",
                Kind::Command => "missing file or path outside the commands directory",
            }
            .into());
        };
        if !self.bounds().hold(fs, c.scope, source, &real) || !(self.can_read)(source) {
            return Err(format!("{} header read refused", c.kind.name()));
        }
        let open = fs
            .open_bounded(&real, MAX_INSTRUCTION_BYTES as u64)
            .map_err(|e| e.to_string())?;
        let h = Header::read(BufReader::new(open), c.kind, root, &directory)?;
        let root = root.to_owned();
        if let Some(patterns) = h.paths {
            c.set_filter(patterns)?;
        }
        let source = &c.source;
        self.diagnostics.extend(
            h.notices
                .into_iter()
                .map(|msg| (source.clone(), msg.to_string())),
        );
        Ok(Skill {
            kind: c.kind,
            name: c.name.clone(),
            scope: c.scope,
            source: source.clone(),
            root,
            directory,
            file,
            project: if c.scope.is_repo() {
                Some(
                    fs.canonicalize(&self.paths.project_root)
                        .map_err(|e| e.to_string())?,
                )
            } else {
                None
            },
            description: h.description,
            version: h.version,
            allowed_tools: h.allowed_tools,
            list_ignored: self.managed_rules_only && c.scope != Scope::Managed,
            disallowed_tools: h.disallowed_tools,
            arguments: h.arguments,
            argument_hint: h.argument_hint,
            user_invocable: h.user_invocable,
            model_invocable: h.model_invocable,
            license: h.license,
            compatibility: h.compatibility,
            metadata: h.metadata,
        })
    }

    fn clear_conflicts(&mut self) {
        self.diagnostics
            .truncate(self.diagnostics.len() - self.conflicts);
        self.conflicts = 0;
    }

    fn choose_at(&mut self, fs: &dyn ReadFs) {
        let path = self.touched.last().unwrap_or(&self.paths.cwd);
        self.current = (!self.trusted || same_project(fs, &self.paths.project_root, path))
            .then(|| path.clone());
        self.choose();
    }

    fn choose(&mut self) {
        self.winners.clear();
        let start = self.diagnostics.len();
        let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, c) in self.candidates.iter().enumerate() {
            if c.applies(self.current.as_deref()) {
                groups.entry(&c.name).or_default().push(i);
            }
        }
        for (name, mut members) in groups {
            members.sort_by_key(|i| self.candidates[*i].rank());
            let winner = &self.candidates[members[0]];
            let tied = members
                .get(1)
                .is_some_and(|i| self.candidates[*i].rank() == winner.rank());
            if !tied {
                self.winners.insert(name.to_owned(), members[0]);
            }
            for &other in &members[1..] {
                let reason = if tied {
                    "ambiguous skill definition with"
                } else {
                    "shadowed by"
                };
                self.diagnostics.push((
                    self.candidates[other].source.clone(),
                    format!("{reason} {}", winner.source.display()),
                ));
            }
        }
        self.conflicts = self.diagnostics.len() - start;
    }
}

/// Where the definitions of each scope may be read from.
pub(crate) struct Bounds<'a> {
    pub root: &'a Path,
    pub trusted: bool,
    pub project: Option<&'a Shut>,
}

impl Bounds<'_> {
    /// Where a folder of definitions in a configuration folder leads, if there is one.
    pub fn open(
        &self,
        fs: &dyn ReadFs,
        config: &Path,
        folder: &str,
        scope: Scope,
    ) -> Result<Option<PathBuf>, String> {
        let dir = config.join(folder);
        match locate(fs, &dir, Some(config)) {
            Located::Missing => Ok(None),
            Located::Skipped(reason) => Err(reason),
            Located::Found(real) if self.hold(fs, scope, &dir, &real) => Ok(Some(real)),
            Located::Found(_) => Err(format!("{folder} directory outside its scope")),
        }
    }

    /// Whether `path`, which leads to `real`, belongs to `scope`.
    pub fn hold(&self, fs: &dyn ReadFs, scope: Scope, path: &Path, real: &Path) -> bool {
        if scope.is_repo() {
            self.trusted
                && fs
                    .canonicalize(self.root)
                    .is_ok_and(|root| same_project(fs, &root, real))
        } else {
            // Even in a trusted folder, never classify a checkout's files as personal.
            self.project
                .is_none_or(|guard| guard.holds(Scope::User, fs, path, real).is_none())
        }
    }
}

fn entries(fs: &dyn ReadFs, real: &Path) -> Result<Vec<PathBuf>, String> {
    let mut entries = fs.read_dir(real).map_err(|e| e.to_string())?;
    entries.sort();
    Ok(entries)
}

/// The Markdown files below a resolved folder, relative to it, and why each other entry
/// there was skipped.
pub(crate) fn markdown_files(fs: &dyn ReadFs, real: &Path) -> Vec<(PathBuf, Result<(), String>)> {
    let mut found = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(at) = folders.pop() {
        let entries = match entries(fs, &real.join(&at)) {
            Ok(entries) => entries,
            Err(why) => {
                found.push((at, Err(why)));
                continue;
            }
        };
        for entry in entries {
            let Some(name) = entry.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let relative = at.join(name);
            let link = matches!(fs.read_link(&entry), Ok(Some(_)));
            if name.ends_with(".md") {
                if link || !fs.is_dir(&entry) {
                    found.push((relative, Ok(())));
                }
            } else if link {
                let why = "linked folders are not read, only linked .md files";
                found.push((relative, Err(why.into())));
            } else if fs.is_dir(&entry) {
                if relative.components().count() < FILE_DEPTH {
                    folders.push(relative);
                } else {
                    found.push((relative, Err("too many folders deep".into())));
                }
            }
        }
    }
    found
}

// A submodule or worktree may have a .git file instead of a directory.
pub(crate) fn same_project(fs: &dyn ReadFs, root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && !path
            .ancestors()
            .take_while(|p| *p != root)
            .any(|p| fs.exists(&p.join(".git")))
}
