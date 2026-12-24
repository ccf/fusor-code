//! Subagent files, which a task can take as its role. The headers and bodies are the
//! folder's or the person's text: callers scan them before use, storage or display.

mod header;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use fusor_protocol::Effort;
use serde_json::Value;

use crate::instructions::Shut;
use crate::rules::split_frontmatter;
use crate::skills::header::hash;
use crate::skills::{
    Bounds, HeaderCheck, disabled_names, enabled, markdown_files, personal_settings, within,
};
use crate::{ConfigPaths, MAX_INSTRUCTION_BYTES, MergedSettings, ReadFs, Scope, TrustState};
use header::File;

/// The folder of role files, and the settings object with the personal switch of each.
const AGENTS: &str = "agents";

const PLUGINS_ONLY: &str = "strictPluginOnlyCustomization";

/// The tools a role leaves a task. They limit and grant nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// The only tools, less those of `disallowed`. `None` sets no such limit.
    pub tools: Option<Vec<String>>,
    pub disallowed: Vec<String>,
}

/// A role as its file declares it.
#[derive(Clone)]
pub struct Role {
    pub name: String,
    pub source: PathBuf,
    pub scope: Scope,
    pub description: String,
    /// Covers the header, the body and where a linked folder leads.
    pub version: String,
    pub limits: Limits,
    /// The mode to be no looser than, by the name settings use.
    pub mode: Option<&'static str>,
    /// `None` for the sidekick's own.
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub max_turns: Option<u32>,
    /// Skills and commands for the task, by name.
    pub skills: Vec<String>,
    /// Whether even a question gets a private copy.
    pub worktree: bool,
    /// Entries of the two tool lists that change nothing in Fusor.
    pub ignored_tools: Vec<String>,
    /// The `agents` folder, as written and resolved.
    root: PathBuf,
    directory: PathBuf,
}

impl Role {
    /// The text after the header, if the file is still the one that was checked. The
    /// caller asks the read policy again first.
    pub fn body(&self, fs: &dyn ReadFs) -> Result<String, String> {
        let text = match fs.canonicalize(&self.root) {
            Ok(now) if now == self.directory => {
                read_file(fs, &resolve(fs, &self.root, &now, &self.source)?)?
            }
            _ => return Err("agents directory changed".into()),
        };
        if version(&self.root, &self.directory, &text) != self.version {
            return Err("role file changed, refresh before using it".into());
        }
        Ok(split_frontmatter(text.trim_start_matches('\u{feff}'))
            .1
            .to_owned())
    }
}

/// Where `source`, a file below `root`, leads without leaving where `root` leads.
fn resolve(
    fs: &dyn ReadFs,
    root: &Path,
    directory: &Path,
    source: &Path,
) -> Result<PathBuf, String> {
    let relative = source.strip_prefix(root).map_err(|_| "missing role file")?;
    within(fs, directory, relative)
        .ok_or_else(|| "missing file or path outside the agents directory".into())
}

fn read_file(fs: &dyn ReadFs, real: &Path) -> Result<String, String> {
    let bytes = fs
        .read_bounded(real, MAX_INSTRUCTION_BYTES as u64)
        .map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|_| "role file is not UTF-8".into())
}

fn version(root: &Path, directory: &Path, text: &str) -> String {
    let linked = directory.as_os_str().as_encoded_bytes();
    if root == directory {
        hash(&[text.as_bytes()])
    } else {
        hash(&[linked, &[0], text.as_bytes()])
    }
}

impl MergedSettings {
    pub fn role_enabled(&self, name: &str) -> bool {
        enabled(&self.value, AGENTS, name)
    }

    /// Whether managed settings leave agents to plugins and managed files. Claude Code reads
    /// a value of the wrong type as true, and ignores a surface it does not know.
    fn plugin_agents_only(&self) -> bool {
        match self.value.get(PLUGINS_ONLY) {
            None => false,
            Some(Value::Bool(on)) => *on,
            Some(Value::Array(surfaces)) => surfaces.iter().any(|s| s == AGENTS),
            Some(_) => true,
        }
    }
}

struct Candidate {
    name: String,
    source: PathBuf,
    /// Its folder's place in the order, first to last.
    place: usize,
    /// `None` keeps a broken or disabled role's place.
    role: Option<Role>,
}

/// The roles a session found. New and changed files wait for a refresh.
pub struct RoleCatalog {
    paths: ConfigPaths,
    trusted: bool,
    project: Option<Shut>,
    can_read: HeaderCheck,
    plugins_only: bool,
    disabled: BTreeSet<String>,
    unavailable: bool,
    roles: BTreeMap<String, Role>,
    diagnostics: Vec<(PathBuf, String)>,
    documentation: Vec<PathBuf>,
}

impl RoleCatalog {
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
            plugins_only: settings.plugin_agents_only(),
            disabled: BTreeSet::new(),
            unavailable: false,
            roles: BTreeMap::new(),
            diagnostics: Vec::new(),
            documentation: Vec::new(),
        };
        catalog.load(fs, disabled_names(&settings.value, AGENTS));
        catalog
    }

    /// The roles that can be used, by name.
    pub fn all(&self) -> impl Iterator<Item = &Role> {
        self.roles.values()
    }

    pub fn get(&self, name: &str) -> Option<&Role> {
        self.roles.get(name)
    }

    /// Why files were skipped, and what was ignored in others.
    pub fn diagnostics(&self) -> &[(PathBuf, String)] {
        &self.diagnostics
    }

    /// Files without a name, which are kept beside the roles and are no fault.
    pub fn documentation(&self) -> &[PathBuf] {
        &self.documentation
    }

    /// Whether the personal settings turn a role off by now.
    pub fn disabled(&self, fs: &dyn ReadFs, name: &str) -> bool {
        self.unavailable
            || self.disabled.contains(name)
            || self
                .personal_disables(fs)
                .is_none_or(|names| names.contains(name))
    }

    pub fn refresh(&mut self, fs: &dyn ReadFs) {
        let off = self.personal_disables(fs);
        self.load(fs, off);
    }

    fn personal_disables(&self, fs: &dyn ReadFs) -> Option<BTreeSet<String>> {
        disabled_names(&personal_settings(fs, &self.paths)?, AGENTS)
    }

    /// `off`: the names turned off, `None` when that cannot be told.
    fn load(&mut self, fs: &dyn ReadFs, off: Option<BTreeSet<String>>) {
        self.roles.clear();
        self.diagnostics.clear();
        self.documentation.clear();
        self.unavailable = off.is_none();
        self.disabled = off.unwrap_or_default();
        if self.unavailable {
            let file = self.paths.fusor_dir.join("settings.json");
            let why = "cannot determine role disables";
            self.diagnostics.push((file, why.into()));
        }
        let mut folders = Vec::new();
        if let Some(dir) = &self.paths.managed_dir {
            folders.push((dir.join(".fusor"), Scope::Managed));
            folders.push((dir.join(".claude"), Scope::Managed));
        }
        if self.trusted {
            let root = &self.paths.project_root;
            folders.push((root.join(".fusor"), Scope::FusorProject));
            folders.push((root.join(".claude"), Scope::Project));
        }
        folders.push((self.paths.fusor_dir.clone(), Scope::FusorUser));
        folders.push((self.paths.claude_dir.clone(), Scope::User));
        let mut found = Vec::new();
        for (place, (config, scope)) in folders.into_iter().enumerate() {
            self.scan(fs, &config, scope, place, &mut found);
        }
        self.choose(found);
    }

    fn bounds(&self) -> Bounds<'_> {
        Bounds {
            root: &self.paths.project_root,
            trusted: self.trusted,
            project: self.project.as_ref(),
        }
    }

    fn scan(
        &mut self,
        fs: &dyn ReadFs,
        config: &Path,
        scope: Scope,
        place: usize,
        found: &mut Vec<Candidate>,
    ) {
        let root = config.join(AGENTS);
        let directory = match self.bounds().open(fs, config, AGENTS, scope) {
            Ok(None) => return,
            Ok(Some(_)) if self.plugins_only && scope != Scope::Managed => {
                let why = format!("{PLUGINS_ONLY} in managed settings turns these agents off");
                return self.diagnostics.push((root, why));
            }
            Ok(Some(real)) => real,
            Err(why) => return self.diagnostics.push((root, why)),
        };
        for (relative, file) in markdown_files(fs, &directory) {
            let source = root.join(relative);
            if let Err(why) = file {
                self.diagnostics.push((source, why));
                continue;
            }
            let text = resolve(fs, &root, &directory, &source).and_then(|real| {
                if self.bounds().hold(fs, scope, &source, &real) && (self.can_read)(&source) {
                    read_file(fs, &real)
                } else {
                    Err("role file read refused".into())
                }
            });
            let file = match &text {
                Ok(text) => header::read(text),
                Err(why) => File::Role(None, Err(why.clone())),
            };
            let (name, header) = match file {
                File::Documentation => {
                    self.documentation.push(source);
                    continue;
                }
                File::Misnamed => {
                    self.diagnostics.push((source, "invalid role name".into()));
                    continue;
                }
                // When nothing else tells the name, the file's own keeps the place.
                File::Role(name, header) => (name.unwrap_or_else(|| stem(&source)), header),
            };
            let role = if self.unavailable || self.disabled.contains(&name) {
                Err("turned off in settings".into())
            } else {
                header.map(|h| {
                    if let Some(notice) = h.notice {
                        self.diagnostics.push((source.clone(), notice));
                    }
                    Role {
                        name: name.clone(),
                        source: source.clone(),
                        scope,
                        description: h.description,
                        version: version(&root, &directory, text.as_deref().unwrap_or_default()),
                        limits: h.limits,
                        mode: h.mode,
                        model: h.model,
                        effort: h.effort,
                        max_turns: h.max_turns,
                        skills: h.skills,
                        worktree: h.worktree,
                        ignored_tools: h.ignored_tools,
                        root: root.clone(),
                        directory: directory.clone(),
                    }
                })
            };
            let role = role
                .map_err(|why| self.diagnostics.push((source.clone(), why)))
                .ok();
            found.push(Candidate {
                name,
                source,
                place,
                role,
            });
        }
    }

    /// Keep the first of each name. Of two in one place neither is used, nor any below.
    fn choose(&mut self, found: Vec<Candidate>) {
        let mut groups: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
        for c in found {
            groups.entry(c.name.clone()).or_default().push(c);
        }
        for (name, group) in groups {
            // The folders were read in order.
            let mut group = group.into_iter();
            let Some(first) = group.next() else { continue };
            let mut tied = false;
            for other in group {
                let reason = if other.place == first.place {
                    tied = true;
                    "ambiguous role definition with"
                } else {
                    "shadowed by"
                };
                let why = format!("{reason} {}", first.source.display());
                self.diagnostics.push((other.source, why));
            }
            if let Some(role) = first.role.filter(|_| !tied) {
                self.roles.insert(name, role);
            }
        }
    }
}

fn stem(source: &Path) -> String {
    let stem = source.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}
