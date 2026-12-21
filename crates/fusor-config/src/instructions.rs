//! Instruction files already in Claude Code format: the `CLAUDE.md` hierarchy, rules and
//! imports, loaded at launch and on demand.
//!
//! Launch order:
//! 1. managed `CLAUDE.md`;
//! 2. `~/.claude/CLAUDE.md`;
//! 3. unconditional `~/.claude/rules/**/*.md`, in path order;
//! 4. the ancestor walk from the highest trusted directory down to `cwd`. Each directory
//!    gives `CLAUDE.md`, `.claude/CLAUDE.md`, at the project root its unconditional
//!    `.claude/rules/**/*.md` in path order, then `CLAUDE.local.md`.
//!
//! Repo files load only when `project_root` is trusted, and a directory above the project
//! root only when that directory is trusted itself. A repo file, or anything it imports,
//! that resolves outside its boundary (the project root, or for a directory above it that
//! directory) is reported and never opened.
//!
//! While `project_root` is not trusted, the person's own files cannot bring its files in
//! either ([`Shut`]): a user file, a user rule or anything one of them imports that resolves
//! inside the project root is reported and never opened.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::fs::ReadFs;
use crate::imports::{ImportCtx, expand_imports_shut};
use crate::paths::ConfigPaths;
use crate::report::ParseReport;
use crate::rules::{RuleGlobs, parse_paths, rule_files, split_frontmatter};
use crate::settings::{Scope, TrustState};

/// A file over this many bytes is skipped and reported.
pub const MAX_INSTRUCTION_BYTES: usize = 4 * 1024 * 1024;

/// An instruction file's text is cut at this many characters, with a marker saying so.
pub const MAX_INSTRUCTION_CHARS: usize = 40_000;

/// Why an instruction file loaded, as the `InstructionsLoaded` hook names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadReason {
    SessionStart,
    NestedTraversal,
    PathGlobMatch,
    /// An imported file. Imports are inlined into the importing file's text, so nothing
    /// loads with this reason yet.
    Include,
}

/// One instruction file, ready for the prompt: frontmatter and block-level HTML comments
/// removed, imports expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFile {
    pub path: PathBuf,
    pub scope: Scope,
    pub text: String,
    pub reason: LoadReason,
}

/// The instruction files for the system prompt at launch, in order. `trust` is asked about
/// `project_root` and then each directory above it.
pub fn load_launch_instructions(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: &dyn Fn(&Path) -> TrustState,
) -> (Vec<InstructionFile>, ParseReport) {
    let mut loader = Loader::new(paths);
    let root = &paths.project_root;
    let trusted = trust(root) == TrustState::Trusted;
    if !trusted {
        loader.shut = Shut::new(paths, fs);
    }
    let mut files = Vec::new();
    let launch = LoadReason::SessionStart;

    if let Some(dir) = &paths.managed_dir {
        files.extend(loader.file(fs, &dir.join("CLAUDE.md"), Scope::Managed, None, launch));
    }
    files.extend(loader.file(
        fs,
        &paths.claude_dir.join("CLAUDE.md"),
        Scope::User,
        None,
        launch,
    ));
    for rule in rule_files(
        fs,
        &paths.claude_dir.join("rules"),
        None,
        &mut loader.report,
    ) {
        files.extend(loader.launch_rule(fs, &rule, Scope::User, None));
    }

    if trusted {
        let mut walk: Vec<&Path> = paths.cwd.ancestors().collect();
        walk.reverse();
        for dir in walk {
            let boundary = if dir.starts_with(root) {
                root.as_path()
            } else if root.starts_with(dir) && trust(dir) == TrustState::Trusted {
                dir
            } else {
                continue;
            };
            let b = Some(boundary);
            files.extend(loader.file(fs, &dir.join("CLAUDE.md"), Scope::Project, b, launch));
            files.extend(loader.file(
                fs,
                &dir.join(".claude/CLAUDE.md"),
                Scope::Project,
                b,
                launch,
            ));
            if dir == root {
                let rules = rule_files(fs, &dir.join(".claude/rules"), b, &mut loader.report);
                for rule in rules {
                    files.extend(loader.launch_rule(fs, &rule, Scope::Project, b));
                }
            }
            files.extend(loader.file(fs, &dir.join("CLAUDE.local.md"), Scope::Local, b, launch));
        }
    }
    (files, loader.report)
}

/// What loads mid-session when a file is read, written or edited: `CLAUDE.md` files in
/// directories between the project root and the touched file, and rules whose `paths`
/// match it. Each file loads once per session.
///
/// Only sessions that load the project's files construct this loader.
pub struct OnDemand {
    cwd: PathBuf,
    nested_repositories: bool,
    loader: Loader,
    rules: Vec<ScopedRule>,
}

struct ScopedRule {
    path: PathBuf,
    real: PathBuf,
    scope: Scope,
    boundary: Option<PathBuf>,
    globs: RuleGlobs,
    body: String,
}

/// An import or symlink can bypass the directory walk. Check the resolved
/// instruction path that `read_text` is about to open, including for imports.
struct OneProject<'a> {
    fs: &'a dyn ReadFs,
    root: &'a Path,
}

impl ReadFs for OneProject<'_> {
    fn read(&self, real: &Path) -> io::Result<Vec<u8>> {
        let root = self.fs.canonicalize(self.root)?;
        if real.starts_with(&root)
            && real
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != root)
                .any(|dir| self.fs.exists(&dir.join(".git")))
        {
            return Err(io::Error::other("instruction inside a nested repository"));
        }
        self.fs.read(real)
    }

    fn exists(&self, p: &Path) -> bool {
        self.fs.exists(p)
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.fs.read_dir(p)
    }

    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        self.fs.read_link(p)
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.fs.canonicalize(p)
    }
}

impl OnDemand {
    /// Indexes the path-scoped rules (user rules match against `cwd`, project rules
    /// against the project root) and marks `launched` as loaded.
    pub fn new(paths: &ConfigPaths, launched: &[InstructionFile], fs: &dyn ReadFs) -> Self {
        Self::for_trust(paths, launched, fs, true)
    }

    /// A grant for one project stops at a nested repository. A tree grant and a
    /// sidekick's checkout keep loading through repository boundaries.
    pub fn for_trust(
        paths: &ConfigPaths,
        launched: &[InstructionFile],
        fs: &dyn ReadFs,
        nested_repositories: bool,
    ) -> Self {
        let mut loader = Loader::new(paths);
        for file in launched {
            let real = fs
                .canonicalize(&file.path)
                .unwrap_or_else(|_| normalize(&file.path));
            loader.seen.insert(real);
        }
        // The launch reported every unreadable rule already; only glob errors are new.
        let mut repeat = ParseReport::default();
        let root = paths.project_root.as_path();
        let project = OneProject { fs, root };
        let fs = if nested_repositories { fs } else { &project };
        let sources = [
            (
                paths.claude_dir.join("rules"),
                Scope::User,
                None,
                &paths.cwd,
            ),
            (
                root.join(".claude/rules"),
                Scope::Project,
                Some(root),
                &paths.project_root,
            ),
        ];
        let mut rules = Vec::new();
        for (dir, scope, boundary, base) in sources {
            for path in rule_files(fs, &dir, boundary, &mut repeat) {
                let Some((real, text)) = read_located(fs, &path, boundary, &mut repeat) else {
                    continue;
                };
                let (frontmatter, body) = split_frontmatter(&text);
                // An empty `paths` matches nothing; the launch reported it.
                let Some(Ok(Some(patterns))) = frontmatter.map(parse_paths) else {
                    continue;
                };
                if patterns.is_empty() {
                    continue;
                }
                let globs = RuleGlobs::new(&patterns, base, &path, &mut loader.report);
                rules.push(ScopedRule {
                    path,
                    real,
                    scope,
                    boundary: boundary.map(Path::to_path_buf),
                    globs,
                    body: body.to_string(),
                });
            }
        }
        Self {
            cwd: paths.cwd.clone(),
            nested_repositories,
            loader,
            rules,
        }
    }

    /// Marks an instruction from the session log as loaded without reading its body again.
    pub fn mark_loaded(&mut self, path: &Path, fs: &dyn ReadFs) {
        let real = match self.rules.iter().find(|rule| rule.path == path) {
            Some(rule) => rule.real.clone(),
            None => match locate(fs, path, Some(&self.loader.project_root)) {
                Located::Found(real) => real,
                Located::Missing => normalize(path),
                Located::Skipped(_) => return,
            },
        };
        self.loader.seen.insert(real);
    }

    /// The instruction files that `touched` (absolute, or relative to `cwd`) brings in
    /// and that have not loaded yet: nested `CLAUDE.md` files from the shallowest
    /// directory down, then matching rules in index order. Directories on the launch walk
    /// (the project root down to `cwd`) are not probed again.
    pub fn on_touch(&mut self, touched: &Path, fs: &dyn ReadFs) -> Vec<InstructionFile> {
        self.load(touched, false, fs)
    }

    /// Like [`OnDemand::on_touch`], for a directory a search reads: its nested `CLAUDE.md`
    /// files come from every directory down to and including `dir`, and rules match `dir`.
    pub fn on_dir(&mut self, dir: &Path, fs: &dyn ReadFs) -> Vec<InstructionFile> {
        self.load(dir, true, fs)
    }

    /// [`OnDemand::on_dir`] when `path` is a directory, otherwise [`OnDemand::on_touch`],
    /// asking `fs`. A network path (`/net`, `/Network`, a leading `//`) loads nothing and is
    /// never passed to `fs`.
    pub fn on_path(&mut self, path: &Path, fs: &dyn ReadFs) -> Vec<InstructionFile> {
        let full = normalize(&self.cwd.join(path));
        if is_network(path) || is_network(&full) {
            return Vec::new();
        }
        if fs.is_dir(&full) {
            self.on_dir(&full, fs)
        } else {
            self.on_touch(&full, fs)
        }
    }

    fn load(&mut self, touched: &Path, is_dir: bool, fs: &dyn ReadFs) -> Vec<InstructionFile> {
        let touched = normalize(&self.cwd.join(touched));
        let mut out = Vec::new();
        let root = self.loader.project_root.clone();
        let project = OneProject { fs, root: &root };
        let fs = if self.nested_repositories {
            fs
        } else {
            &project
        };
        let rel = touched
            .strip_prefix(&root)
            .ok()
            .and_then(|r| if is_dir { Some(r) } else { r.parent() });
        if let Some(rel) = rel {
            let b = Some(root.as_path());
            let nested = LoadReason::NestedTraversal;
            let mut dir = root.clone();
            for part in rel.components() {
                dir.push(part);
                // A worktree or submodule can have a .git file instead of a directory.
                if !self.nested_repositories && fs.exists(&dir.join(".git")) {
                    break;
                }
                // The launch walk already settled every file from the root down to `cwd`:
                // loaded, skipped and reported, or absent.
                if self.cwd.starts_with(&dir) {
                    continue;
                }
                for (name, scope) in [
                    ("CLAUDE.md", Scope::Project),
                    (".claude/CLAUDE.md", Scope::Project),
                    ("CLAUDE.local.md", Scope::Local),
                ] {
                    out.extend(self.loader.file(fs, &dir.join(name), scope, b, nested));
                }
            }
        }
        for rule in &self.rules {
            if self.loader.seen.contains(&rule.real) || !rule.globs.matches(&touched) {
                continue;
            }
            self.loader.seen.insert(rule.real.clone());
            out.push(self.loader.finish(
                fs,
                &rule.path,
                rule.scope,
                rule.boundary.as_deref(),
                &rule.body,
                LoadReason::PathGlobMatch,
            ));
        }
        out
    }

    /// What on-demand loading skipped or could not read since the last call.
    pub fn take_report(&mut self) -> ParseReport {
        std::mem::take(&mut self.loader.report)
    }
}

/// A project whose files the session does not load, as the person's own instruction files
/// see it. A read of theirs (the file itself, a rule, an import at any depth) whose resolved
/// path is inside the project root, or passes through it at any step of its resolution
/// ([`Shut::holds`]), is skipped and reported. So a link or an `@path` in `~/.claude`
/// cannot bring in what the folder's author wrote, and a link the folder's author ships
/// cannot send such a read on to another file of the person's.
///
/// This holds for an ordinary folder the person did not trust. A project root too broad to
/// trust (the home directory, a directory above it, `/`) is never shut: there "inside the
/// project root" says nothing about who wrote a file, and the person's own files, their
/// imports and their links load as they always did.
///
/// An ordinary folder has no exception. Where the person's configuration directory is
/// inside the project root, links into it, or is the project root itself, their instruction
/// files there are skipped like any other path in the folder: from the path alone nothing
/// tells them from what the folder's author wrote, and the skip lines say why none loaded.
#[derive(Clone)]
pub(crate) struct Shut {
    /// The project root, resolved.
    root: PathBuf,
    /// The project root as written, lexically normalized.
    written_root: PathBuf,
    /// What a relative path is read against.
    cwd: PathBuf,
}

/// The most links one path is followed through, as the system's own limit is.
const MAX_LINK_HOPS: u32 = 40;

impl Shut {
    /// `None` for a project root too broad to trust.
    pub(crate) fn new(paths: &ConfigPaths, fs: &dyn ReadFs) -> Option<Self> {
        let resolved = |p: &Path| fs.canonicalize(p).unwrap_or_else(|_| normalize(p));
        let root = resolved(&paths.project_root);
        if crate::trust::too_broad(&root, &resolved(&paths.home)) {
            return None;
        }
        Some(Self {
            root,
            written_root: normalize(&paths.project_root),
            cwd: paths.cwd.clone(),
        })
    }

    fn inside(&self, p: &Path) -> bool {
        p.starts_with(&self.root) || p.starts_with(&self.written_root)
    }

    /// Whether a read a `scope` file asked for is the folder's: `Some` with the folder
    /// path to name. `written` is the path as asked and `real` where it resolved.
    ///
    /// The read is the folder's when its path passes through the project root at any step
    /// of its resolution, not only when it ends there: a link the folder's author ships
    /// could otherwise lead the person's own import out again, to any file of the
    /// person's the author cared to name. So the path is walked a component and a link at
    /// a time, and it is the folder's if the path as written, any path on the way, or the
    /// path it ends at is inside the root. A walk that fails, or runs through more than
    /// [`MAX_LINK_HOPS`] links, is the folder's too.
    pub(crate) fn holds(
        &self,
        scope: Scope,
        fs: &dyn ReadFs,
        written: &Path,
        real: &Path,
    ) -> Option<PathBuf> {
        if scope != Scope::User {
            return None;
        }
        if self.inside(real) {
            return Some(real.to_path_buf());
        }
        let written = normalize(&self.cwd.join(written));
        if self.inside(&written) {
            return Some(written);
        }
        match self.walked_through(fs, &written) {
            Ok(through) => through,
            Err(_) => Some(written),
        }
    }

    /// The last path inside the root that resolving `path` (absolute, normalized) goes
    /// through, if any. The system follows no link here: each link's text is read and
    /// walked in turn.
    fn walked_through(&self, fs: &dyn ReadFs, path: &Path) -> io::Result<Option<PathBuf>> {
        let mut pending: VecDeque<Step> = steps(path).into();
        let mut at = PathBuf::from("/");
        let mut through = None;
        let mut hops = 0;
        while let Some(step) = pending.pop_front() {
            let name = match step {
                Step::Root => {
                    at = PathBuf::from("/");
                    continue;
                }
                Step::Up => {
                    at.pop();
                    continue;
                }
                Step::Name(name) => name,
            };
            let next = at.join(name);
            if self.inside(&next) {
                through = Some(next.clone());
            }
            match fs.read_link(&next)? {
                Some(target) => {
                    hops += 1;
                    if hops > MAX_LINK_HOPS {
                        return Err(io::Error::other("too many links"));
                    }
                    // The rest of the path follows the link's own text.
                    for step in steps(&target).into_iter().rev() {
                        pending.push_front(step);
                    }
                }
                None => at = next,
            }
        }
        Ok(through)
    }
}

/// One step of a path being resolved by [`Shut::walked_through`].
enum Step {
    Root,
    Up,
    Name(std::ffi::OsString),
}

fn steps(p: &Path) -> Vec<Step> {
    p.components()
        .filter_map(|c| match c {
            Component::RootDir | Component::Prefix(_) => Some(Step::Root),
            Component::ParentDir => Some(Step::Up),
            Component::Normal(n) => Some(Step::Name(n.to_owned())),
            Component::CurDir => None,
        })
        .collect()
}

/// Reads instruction files once each, by resolved path, and records what it skips.
struct Loader {
    home: PathBuf,
    project_root: PathBuf,
    /// Set while the project's files are not loaded.
    shut: Option<Shut>,
    seen: HashSet<PathBuf>,
    /// Files already reported and skipped, by written and resolved path, so a later touch
    /// neither re-reads nor re-reports them.
    skipped: HashSet<PathBuf>,
    report: ParseReport,
}

impl Loader {
    fn new(paths: &ConfigPaths) -> Self {
        Self {
            home: paths.home.clone(),
            project_root: paths.project_root.clone(),
            shut: None,
            seen: HashSet::new(),
            skipped: HashSet::new(),
            report: ParseReport::default(),
        }
    }

    /// A `CLAUDE.md`-style file, if present, inside `boundary` and not loaded already.
    fn file(
        &mut self,
        fs: &dyn ReadFs,
        path: &Path,
        scope: Scope,
        boundary: Option<&Path>,
        reason: LoadReason,
    ) -> Option<InstructionFile> {
        let (real, text) = self.read(fs, path, scope, boundary)?;
        self.seen.insert(real);
        Some(self.finish(fs, path, scope, boundary, &text, reason))
    }

    /// A rule at launch: loaded only if it has no `paths`, or its frontmatter is bad.
    fn launch_rule(
        &mut self,
        fs: &dyn ReadFs,
        path: &Path,
        scope: Scope,
        boundary: Option<&Path>,
    ) -> Option<InstructionFile> {
        let (real, text) = self.read(fs, path, scope, boundary)?;
        let (frontmatter, body) = split_frontmatter(&text);
        match frontmatter.map(parse_paths) {
            Some(Ok(Some(patterns))) => {
                if patterns.is_empty() {
                    self.report.file_errors.push((
                        path.to_path_buf(),
                        "rule has an empty `paths`; it will never load".to_string(),
                    ));
                }
                return None;
            }
            Some(Err(e)) => self.report.file_errors.push((
                path.to_path_buf(),
                format!("frontmatter does not parse ({e}); loaded as unconditional"),
            )),
            None | Some(Ok(None)) => {}
        }
        self.seen.insert(real);
        Some(self.finish(fs, path, scope, boundary, body, LoadReason::SessionStart))
    }

    fn read(
        &mut self,
        fs: &dyn ReadFs,
        path: &Path,
        scope: Scope,
        boundary: Option<&Path>,
    ) -> Option<(PathBuf, String)> {
        let written = normalize(path);
        if self.skipped.contains(&written) {
            return None;
        }
        let real = match locate(fs, path, boundary) {
            Located::Found(real) => real,
            Located::Missing => return None,
            Located::Skipped(why) => {
                self.report.file_errors.push((path.to_path_buf(), why));
                self.skipped.insert(written);
                return None;
            }
        };
        if self.seen.contains(&real) || self.skipped.contains(&real) {
            return None;
        }
        if let Some(shut) = &self.shut
            && let Some(folders) = shut.holds(scope, fs, path, &real)
        {
            self.report.skip_in_folder(path, folders);
            self.skipped.insert(written);
            return None;
        }
        match read_text(fs, &real, path, &mut self.report) {
            Some(text) => Some((real, text)),
            None => {
                self.skipped.insert(written);
                self.skipped.insert(real);
                None
            }
        }
    }

    fn finish(
        &mut self,
        fs: &dyn ReadFs,
        path: &Path,
        scope: Scope,
        boundary: Option<&Path>,
        text: &str,
        reason: LoadReason,
    ) -> InstructionFile {
        let ctx = ImportCtx {
            scope,
            project_root: boundary.unwrap_or(&self.project_root),
            home: &self.home,
        };
        let text = expand_imports_shut(
            &strip_html_comments(text),
            path,
            &ctx,
            fs,
            &mut self.report,
            self.shut.as_ref(),
        );
        let text = truncate(text, path);
        InstructionFile {
            path: path.to_path_buf(),
            scope,
            text,
            reason,
        }
    }
}

/// Where a path leads, checked before anything opens it.
pub(crate) enum Located {
    /// The resolved path, inside the boundary if there is one.
    Found(PathBuf),
    Missing,
    /// Refused or unresolvable, with the reason to report. Never opened.
    Skipped(String),
}

/// Resolves `path`. A network path (`/net`, `/Network`, a leading `//`) is refused before
/// the filesystem sees it, and so is a path lexically outside the boundary, if there is
/// one. The resolved path is checked again for both, so a symlink cannot lead out.
pub(crate) fn locate(fs: &dyn ReadFs, path: &Path, boundary: Option<&Path>) -> Located {
    let outside = || Located::Skipped("resolves outside the project; skipped, not read".into());
    let network = || Located::Skipped("is on a network path; skipped, not read".into());
    if is_network(path) {
        return network();
    }
    let path = normalize(path);
    if is_network(&path) {
        return network();
    }
    if let Some(boundary) = boundary
        && !path.starts_with(normalize(boundary))
    {
        return outside();
    }
    let real = match fs.canonicalize(&path) {
        Ok(real) => real,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Located::Missing,
        Err(e) => return Located::Skipped(e.to_string()),
    };
    if is_network(&real) {
        return network();
    }
    if let Some(boundary) = boundary {
        let real_boundary = fs
            .canonicalize(boundary)
            .unwrap_or_else(|_| normalize(boundary));
        if !real.starts_with(real_boundary) {
            return outside();
        }
    }
    Located::Found(real)
}

/// Whether `p` names a network mount (`/net`, `/Network`, in any case, since macOS volumes
/// are usually case-insensitive) or a `//host` path, which resolving could make the system
/// contact a host.
fn is_network(p: &Path) -> bool {
    if p.to_string_lossy().starts_with("//") {
        return true;
    }
    let mut parts = p.components();
    parts.next() == Some(Component::RootDir)
        && parts
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|c| c.eq_ignore_ascii_case("net") || c.eq_ignore_ascii_case("network"))
}

/// Locates and reads `path`, reporting a skip against `path`.
fn read_located(
    fs: &dyn ReadFs,
    path: &Path,
    boundary: Option<&Path>,
    report: &mut ParseReport,
) -> Option<(PathBuf, String)> {
    let real = match locate(fs, path, boundary) {
        Located::Found(real) => real,
        Located::Missing => return None,
        Located::Skipped(why) => {
            report.file_errors.push((path.to_path_buf(), why));
            return None;
        }
    };
    let text = read_text(fs, &real, path, report)?;
    Some((real, text))
}

/// `text` cut at `MAX_INSTRUCTION_CHARS` characters, with a marker naming the file to
/// read for the rest.
fn truncate(text: String, path: &Path) -> String {
    match text.char_indices().nth(MAX_INSTRUCTION_CHARS) {
        None => text,
        Some((at, _)) => format!(
            "{}\n\n[Instruction file truncated at {MAX_INSTRUCTION_CHARS} characters. \
             Read {} for the rest.]\n",
            &text[..at],
            path.display()
        ),
    }
}

/// Reads an already located file, skipping one over the size limit. Problems are
/// reported against `shown`, the path as the user wrote or sees it.
pub(crate) fn read_text(
    fs: &dyn ReadFs,
    real: &Path,
    shown: &Path,
    report: &mut ParseReport,
) -> Option<String> {
    match fs.read(real) {
        Ok(bytes) if bytes.len() > MAX_INSTRUCTION_BYTES => {
            report.file_errors.push((
                shown.to_path_buf(),
                format!(
                    "{} bytes is over the 4 MiB limit for instruction files; skipped",
                    bytes.len()
                ),
            ));
            None
        }
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => {
            report
                .file_errors
                .push((shown.to_path_buf(), e.to_string()));
            None
        }
    }
}

/// `p` with `.` and `..` resolved lexically. `..` at the root stays at the root.
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in p.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A fenced-code marker at the start of `line`: its character, its length, and whether
/// nothing but whitespace follows it (which a closing fence needs).
pub(crate) fn fence_marker(line: &str) -> Option<(char, usize, bool)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = trimmed.chars().take_while(|c| *c == ch).count();
    (len >= 3).then(|| (ch, len, trimmed[len..].trim().is_empty()))
}

/// `text` without block-level HTML comments (a comment that starts a line), outside
/// fenced code. Text after a comment's closing `-->` on the same line is kept.
pub(crate) fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_comment = false;
    let mut fence: Option<(char, usize)> = None;
    let keep_rest = |rest: &str, out: &mut String| {
        if !rest.trim().is_empty() {
            out.push_str(rest);
        }
    };
    for line in text.split_inclusive('\n') {
        if in_comment {
            if let Some(end) = line.find("-->") {
                in_comment = false;
                keep_rest(&line[end + 3..], &mut out);
            }
            continue;
        }
        if let Some(open) = fence {
            if fence_marker(line).is_some_and(|m| m.0 == open.0 && m.1 >= open.1 && m.2) {
                fence = None;
            }
            out.push_str(line);
            continue;
        }
        if let Some((ch, len, _)) = fence_marker(line) {
            fence = Some((ch, len));
            out.push_str(line);
            continue;
        }
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() <= 3
            && let Some(after) = trimmed.strip_prefix("<!--")
        {
            match after.find("-->") {
                Some(end) => keep_rest(&after[end + 3..], &mut out),
                None => in_comment = true,
            }
            continue;
        }
        out.push_str(line);
    }
    out
}
