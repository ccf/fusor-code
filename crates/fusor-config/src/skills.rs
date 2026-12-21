//! Local skill discovery. Only headers and applicable descriptions are read here.
//! Callers check the current read policy again before loading an individual file,
//! and scan all metadata and text before use, storage or display.

mod header;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::instructions::{Located, Shut, locate, normalize};
use crate::rules::{RuleGlobs, split_frontmatter};
use crate::{
    ConfigPaths, FOLDER_SETTINGS_CAP, MAX_INSTRUCTION_BYTES, MergedSettings, ParseReport, ReadFs,
    Scope, TrustState,
};
use header::Header;

// These names belong to the chat, even when a particular command is unavailable.
const RESERVED: &[&str] = &[
    "help",
    "model",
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

/// The selected header. Source and version together identify the resolved
/// directory, declaration and fallback description. An executable would need
/// a separate hash covering its contents.
#[derive(Clone)]
pub struct Skill {
    pub name: String,
    pub source: PathBuf,
    pub scope: Scope,
    pub description: String,
    pub version: String,
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
    pub arguments: Vec<String>,
    pub argument_hint: Option<String>,
    pub user_invocable: bool,
    pub model_invocable: bool,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: Option<String>,
    directory: PathBuf,
    project: Option<PathBuf>,
}

impl Skill {
    /// Resolve again after the policy check. Neither a changed directory nor a
    /// changed declaration can supply a body under a previous set of restrictions.
    pub fn body(&self, fs: &dyn ReadFs) -> Result<String, String> {
        let path = self.resolve(fs, Path::new("SKILL.md"))?;
        let bytes = fs
            .read_bounded(&path, MAX_INSTRUCTION_BYTES as u64)
            .map_err(|e| e.to_string())?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "skill is not UTF-8")?;
        let dir = self.source.parent().ok_or("missing skill directory")?;
        if Header::read(bytes.as_slice(), dir, &self.directory)?.version != self.version {
            return Err("skill header changed, refresh before using it".into());
        }
        Ok(split_frontmatter(text.trim_start_matches('\u{feff}'))
            .1
            .to_owned())
    }

    /// Resolve a reference without reading it. Return its spelling so that the
    /// ordinary read policy sees both the original path and any resolved links.
    pub fn support_path(&self, fs: &dyn ReadFs, relative: &Path) -> Result<PathBuf, String> {
        if relative.file_name().is_none()
            || relative
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
        {
            return Err("expected a file relative to the skill directory".into());
        }
        let path = self.resolve(fs, relative)?;
        let declaration = self.resolve(fs, Path::new("SKILL.md"))?;
        if path == declaration {
            return Err("the skill declaration is not a supporting file".into());
        }
        Ok(self
            .source
            .parent()
            .ok_or("missing skill directory")?
            .join(relative))
    }

    fn resolve(&self, fs: &dyn ReadFs, relative: &Path) -> Result<PathBuf, String> {
        let dir = self.source.parent().ok_or("missing skill directory")?;
        let real = within(fs, &self.directory, relative)
            .ok_or("missing file or path outside the skill directory")?;
        if fs.canonicalize(dir).ok().as_ref() != Some(&self.directory)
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
fn within(fs: &dyn ReadFs, base: &Path, relative: &Path) -> Option<PathBuf> {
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
        enabled(&self.value, name)
    }

    /// A personal off switch cannot be overridden by a repository.
    pub fn skill_shell(&self) -> bool {
        self.value
            .pointer("/extensions/skillShell")
            .is_none_or(|v| v == true)
            && self
                .value
                .get("disableSkillShellExecution")
                .is_none_or(|v| v == false)
    }
}

fn enabled(settings: &Value, name: &str) -> bool {
    settings.get("skills").is_none_or(|skills| {
        skills.is_object()
            && skills.get(name).is_none_or(|entry| {
                entry.is_object() && entry.get("enabled").is_none_or(|flag| flag == true)
            })
    })
}

fn disabled_names(settings: &Value) -> Option<BTreeSet<String>> {
    let Some(skills) = settings.get("skills") else {
        return Some(BTreeSet::new());
    };
    Some(
        skills
            .as_object()?
            .keys()
            .filter(|name| !enabled(settings, name))
            .cloned()
            .collect(),
    )
}

/// A missing settings file means defaults. A file we can no longer interpret
/// could contain new disables, so withhold skills until the file is fixed.
fn personal_settings(fs: &dyn ReadFs, paths: &ConfigPaths) -> Option<Value> {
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
    name: String,
    source: PathBuf,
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

    fn rank(&self) -> (u8, Reverse<usize>, bool) {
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
        )
    }

    fn applies(&self, path: Option<&Path>) -> bool {
        (!self.scope.is_repo() || path.is_some_and(|p| p.starts_with(&self.base)))
            && self
                .filter
                .as_ref()
                .is_none_or(|(_, g)| path.is_some_and(|p| g.matches(p)))
    }
}

type HeaderCheck = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// A session's discovered declarations. New entries in an already visited
/// directory wait for an explicit refresh.
#[derive(Clone)]
pub struct SkillCatalog {
    paths: ConfigPaths,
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
        };
        catalog.load(fs, Some(&settings.value));
        catalog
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
            .find(|s| s.source == source && s.version == version && s.model_invocable)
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
        let mut names = disabled_names(&personal_settings(fs, &self.paths)?)?;
        names.extend(self.disabled.iter().cloned());
        Some(names)
    }

    pub fn refresh(&mut self, fs: &dyn ReadFs) {
        let settings = personal_settings(fs, &self.paths);
        self.load(fs, settings.as_ref());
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
            let Some(name) = source
                .parent()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
            else {
                continue;
            };
            let Some(config) = source.ancestors().nth(3) else {
                continue;
            };
            let (version, scope, paths) = match pin {
                SkillPin::Declaration {
                    version,
                    scope,
                    paths,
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
                name: name.to_owned(),
                source: source.clone(),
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

    fn load(&mut self, fs: &dyn ReadFs, settings: Option<&Value>) {
        let visited = std::mem::take(&mut self.visited);
        self.candidates.clear();
        self.diagnostics.clear();
        self.conflicts = 0;
        let names = settings.and_then(disabled_names);
        self.unavailable = names.is_none();
        self.disabled = names.unwrap_or_default();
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
                self.scan(fs, &at.join(".fusor"), &at, Scope::FusorProject);
                self.scan(fs, &at.join(".claude"), &at, Scope::Project);
            }
        }
    }

    fn scan(&mut self, fs: &dyn ReadFs, config: &Path, base: &Path, scope: Scope) {
        let dir = config.join("skills");
        let real = match locate(fs, &dir, Some(config)) {
            Located::Missing => return,
            Located::Skipped(reason) => {
                self.diagnostics.push((dir, reason));
                return;
            }
            Located::Found(real) => real,
        };
        if !self.in_scope(fs, scope, &dir, &real) {
            self.diagnostics
                .push((dir, "skill directory outside its scope".into()));
            return;
        }
        let mut entries = match fs.read_dir(&real) {
            Ok(entries) => entries,
            Err(e) => {
                self.diagnostics.push((dir, e.to_string()));
                return;
            }
        };
        entries.sort();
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
            if RESERVED.contains(&name)
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                self.diagnostics
                    .push((source, "invalid or reserved skill name".into()));
                continue;
            }
            let mut candidate = Candidate {
                name: name.to_string(),
                source,
                scope,
                base: base.to_path_buf(),
                filter: None,
                skill: None,
            };
            match self.read(fs, &dir, &mut candidate) {
                Ok(skill) => candidate.skill = Some(skill),
                Err(why) => self.diagnostics.push((candidate.source.clone(), why)),
            }
            self.candidates.push(candidate);
        }
    }

    fn in_scope(&self, fs: &dyn ReadFs, scope: Scope, path: &Path, real: &Path) -> bool {
        if scope.is_repo() {
            self.trusted
                && fs
                    .canonicalize(&self.paths.project_root)
                    .is_ok_and(|root| same_project(fs, &root, real))
        } else {
            // Even in a trusted folder, never classify a checkout's files as personal.
            self.project
                .as_ref()
                .is_none_or(|guard| guard.holds(Scope::User, fs, path, real).is_none())
        }
    }

    fn read(&mut self, fs: &dyn ReadFs, root: &Path, c: &mut Candidate) -> Result<Skill, String> {
        if self.unavailable || self.disabled.contains(&c.name) {
            return Err("disabled in personal settings".into());
        }
        let source = &c.source;
        let dir = source.parent().ok_or("missing skill directory")?;
        let Located::Found(directory) = locate(fs, dir, Some(root)) else {
            return Err("skill directory escapes its scope".into());
        };
        let Some(real) = within(fs, &directory, Path::new("SKILL.md")) else {
            return Err("missing SKILL.md or path outside the skill directory".into());
        };
        if !self.in_scope(fs, c.scope, source, &real) || !(self.can_read)(source) {
            return Err("skill header read refused".into());
        }
        let file = fs
            .open_bounded(&real, MAX_INSTRUCTION_BYTES as u64)
            .map_err(|e| e.to_string())?;
        let h = Header::read(BufReader::new(file), dir, &directory)?;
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
            name: c.name.clone(),
            scope: c.scope,
            source: source.clone(),
            directory,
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

// A submodule or worktree may have a .git file instead of a directory.
fn same_project(fs: &dyn ReadFs, root: &Path, path: &Path) -> bool {
    path.starts_with(root)
        && !path
            .ancestors()
            .take_while(|p| *p != root)
            .any(|p| fs.exists(&p.join(".git")))
}
