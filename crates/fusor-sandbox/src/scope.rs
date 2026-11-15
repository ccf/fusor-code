//! Scopes (Ruling S15), the shared read set and the fixed denies (Ruling S16).
//!
//! A [`ScopePolicy`] is a set of lists over canonical paths. How they combine, which the
//! platform layers reproduce and [`ScopePolicy::readable`] and [`ScopePolicy::writable`]
//! state as code:
//!
//! - **Masks win.** A path under a mask, or a `.env`-family name below a mask root, can be
//!   neither read nor written.
//! - **Otherwise the most specific entry wins.** Among the read and write roots, the fixed
//!   denies and the read-only subpaths that hold a path, the longest decides; at a tie the
//!   stricter does. So the scope's own task directory, inside the tasks root's deny, is
//!   writable, a read-only `work/.git` inside it is not, and the linked worktree's own
//!   per-worktree directory inside a read-only `worktrees/` is writable again.
//! - **Literals.** A [`ReadOnly::Literal`], a [`ReadOnly::GitEntry`] and an `ancestors`
//!   entry are never writable themselves (no rename, unlink or replace); a git entry's and an
//!   ancestor's contents follow the rules above.
//!
//! The builders never let a root reach into a home secret: a shared read root inside a fixed
//! deny is dropped, and a scope whose own directory is inside a home secret gets no roots at all.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use fusor_config::SandboxSettings;
use fusor_policy::{home_secret_paths, is_env_name};
use fusor_protocol::task::TaskId;

use crate::ProxyEndpoint;
use crate::widen::Widen;

/// Which run a scope belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeKind {
    Sidekick { task: TaskId },
    Gate { n: u32 },
    Lead,
}

/// A read-only entry inside a scope's writes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadOnly {
    /// The path and everything below it, the path itself included (macOS `subpath`, Linux
    /// `--ro-bind`).
    Subpath(PathBuf),
    /// The path itself only: a single file, such as a git `config` or a gitfile (macOS
    /// `literal`, Linux `--ro-bind`).
    Literal(PathBuf),
    /// A `.git` directory that cannot be renamed, unlinked or replaced, whose contents stay
    /// writable (the lead's own repository): macOS `literal`, Linux a self-bind.
    GitEntry(PathBuf),
}

impl ReadOnly {
    pub fn path(&self) -> &Path {
        match self {
            Self::Subpath(p) | Self::Literal(p) | Self::GitEntry(p) => p,
        }
    }
}

/// The toolchain directories under home the sandbox reads (Ruling S16; the sandbox spike's
/// narrowed roots), narrower than the policy's `TOOLCHAIN_DIRS`. They are never walked.
pub const SANDBOX_TOOLCHAIN_READS: &[&str] = &[
    ".cargo/registry",
    ".cargo/git",
    ".cargo/bin",
    ".rustup/toolchains",
    ".npm",
    ".cache/pip",
    ".cache/uv",
    "go/pkg/mod",
    ".cache/go-build",
];

/// Whether a credential name matches a regular file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    File,
    Dir,
}

/// The spike's credential names (Ruling S16), each relative to the directory it sits in.
/// The bare `credentials` and `credentials.toml` count only under their anchoring
/// directories, which the entries spell out. The mask walk (Task 21) matches them at any
/// depth; the toolchain roots, which are not walked, get them at their top level.
pub const CREDENTIAL_NAMES: &[(&str, CredentialKind)] = &[
    (".npmrc", CredentialKind::File),
    (".yarnrc.yml", CredentialKind::File),
    (".pypirc", CredentialKind::File),
    (".netrc", CredentialKind::File),
    (".git-credentials", CredentialKind::File),
    (".docker/config.json", CredentialKind::File),
    (".cargo/credentials", CredentialKind::File),
    (".cargo/credentials.toml", CredentialKind::File),
    (".aws/credentials", CredentialKind::File),
    (".gem/credentials", CredentialKind::File),
    ("gh/hosts.yml", CredentialKind::File),
    (".ssh", CredentialKind::Dir),
    (".config/gh", CredentialKind::Dir),
];

#[cfg(target_os = "macos")]
const SYSTEM_READS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/System",
    "/Library/Developer",
    "/private/etc",
    "/opt/homebrew",
];

#[cfg(not(target_os = "macos"))]
const SYSTEM_READS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/host.conf",
    "/etc/gai.conf",
    "/etc/localtime",
    "/etc/passwd",
    "/etc/group",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
];

/// The shared read set (Ruling S16): the platform's system roots, the narrowed toolchain
/// roots and the user's `sandbox.readPaths`, each canonical and existing, plus the credential
/// names found at the top of each toolchain root, which every scope masks. macOS's literal
/// `/` (for dyld) and Linux's fresh `/proc`, `/dev` and `/tmp` are the platform layers'.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedReads {
    pub system: Vec<PathBuf>,
    pub toolchain: Vec<PathBuf>,
    pub read_paths: Vec<PathBuf>,
    pub toolchain_denies: Vec<PathBuf>,
}

impl SharedReads {
    /// `settings.read_paths` come from `~/.fusor/settings.json` only (Task 19). A root that
    /// does not exist or cannot be resolved is left out, and so is a toolchain root that
    /// resolves to home or above it.
    pub fn new(home: &Path, settings: &SandboxSettings) -> SharedReads {
        let existing = |p: &Path| canonical(p).filter(|c| std::fs::metadata(c).is_ok());
        let system = sorted(SYSTEM_READS.iter().filter_map(|p| existing(Path::new(p))));
        let home_c = canonical(home);
        let toolchain = sorted(
            SANDBOX_TOOLCHAIN_READS
                .iter()
                .filter_map(|rel| existing(&home.join(rel)))
                .filter(|c| home_c.as_ref().is_none_or(|h| !h.starts_with(c))),
        );
        let read_paths = sorted(settings.read_paths.iter().filter_map(|p| existing(p)));
        let toolchain_denies = sorted(toolchain.iter().flat_map(|root| {
            CREDENTIAL_NAMES
                .iter()
                .filter(|(name, kind)| {
                    std::fs::symlink_metadata(root.join(name)).is_ok_and(|m| match kind {
                        // A link counts too: reading it reads whatever it points at.
                        CredentialKind::File => !m.is_dir(),
                        CredentialKind::Dir => m.is_dir() || m.file_type().is_symlink(),
                    })
                })
                .flat_map(|(name, _)| deny_forms(&root.join(name)))
                .collect::<Vec<_>>()
        }));
        SharedReads {
            system,
            toolchain,
            read_paths,
            toolchain_denies,
        }
    }

    fn roots(&self) -> impl Iterator<Item = &PathBuf> {
        self.system
            .iter()
            .chain(&self.toolchain)
            .chain(&self.read_paths)
    }
}

/// The denies every scope gets wherever they fall: home's fixed secret paths
/// (`fusor_policy::is_secret_path`'s list, and the Claude directory's credentials file),
/// Fusor's directory and the tasks root; and the Claude directory, read-only wherever it
/// falls under a write root (Ruling S16).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixedDenies {
    pub secrets: Vec<PathBuf>,
    pub fusor_dir: PathBuf,
    pub tasks_dir: PathBuf,
    pub read_only: Vec<PathBuf>,
}

impl FixedDenies {
    pub fn new(home: &Path, fusor_dir: &Path, claude_dir: &Path, tasks_dir: &Path) -> Self {
        let secrets = sorted(
            home_secret_paths(home)
                .iter()
                .chain([&claude_dir.join(".credentials.json")])
                .flat_map(|p| deny_forms(p)),
        );
        FixedDenies {
            secrets,
            fusor_dir: deny_form(fusor_dir),
            tasks_dir: deny_form(tasks_dir),
            read_only: deny_forms(claude_dir),
        }
    }

    fn all(&self) -> Vec<PathBuf> {
        let mut all = self.secrets.clone();
        all.extend(deny_forms(&self.fusor_dir));
        all.extend(deny_forms(&self.tasks_dir));
        sorted(all)
    }

    fn in_secret(&self, p: &Path) -> bool {
        self.secrets.iter().any(|s| p.starts_with(s))
    }
}

/// The user's repository's git directories, as `UserGit` finds them: the common directory,
/// the per-worktree directory when the project root is a linked worktree, and the `.git`
/// entry (a directory, or a linked worktree's gitfile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserGitDirs {
    pub common: PathBuf,
    pub worktree: Option<PathBuf>,
    pub entry: PathBuf,
    pub entry_is_file: bool,
}

/// What the lead scope is built from (Ruling S15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadScopeInputs {
    pub project_root: PathBuf,
    /// The overlay's write roots: a takeover's `work/` (Ruling 42).
    pub write_roots: Vec<PathBuf>,
    /// `None`: no repository (a Ruling 77 fallback).
    pub git_dirs: Option<UserGitDirs>,
    /// The effective `core.hooksPath`.
    pub hooks_path: Option<PathBuf>,
    /// The resolved hook, program (`UserRepo::program_paths`) and include targets of the
    /// repository's config.
    pub git_targets: Vec<PathBuf>,
    /// Existing nested `.git` entries under the roots, from the mask walk.
    pub nested_git: Vec<PathBuf>,
    /// `~/.gitconfig` and `$XDG_CONFIG_HOME/git/`; the builder adds their includes.
    pub git_config_reads: Vec<PathBuf>,
    pub home: PathBuf,
    /// The mask walk's masks under the lead's roots.
    pub masks: Vec<PathBuf>,
    /// Protected entries still absent after Ruling S46's creation attempt.
    pub missing: Vec<PathBuf>,
}

/// What one sandboxed command may reach. Every list is sorted and holds canonical paths
/// (a path that does not exist yet: its longest existing ancestor canonicalised, the rest
/// appended). A protected or masked entry that is a link is listed twice: as the link
/// itself, its directory canonical, so it cannot be replaced, and as its target (for a link
/// that does not resolve yet, where it would lead). See the module documentation for how the
/// lists combine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopePolicy {
    pub kind: ScopeKind,
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub read_only: Vec<ReadOnly>,
    /// The directories strictly between a write root and each read-only entry, mask, fixed
    /// deny or must-stay-absent path below it: never renamed, removed or replaced.
    pub ancestors: Vec<PathBuf>,
    pub masks: Vec<PathBuf>,
    /// The roots below which every `.env`-family name is masked, existing or not.
    pub mask_roots: Vec<PathBuf>,
    pub fixed_denies: Vec<PathBuf>,
    /// The lead's tamper-check baseline: protected paths that must still be absent after
    /// each command, and each `.git` entry's device and inode.
    pub absent_must_stay: Vec<PathBuf>,
    pub git_entry_id: Vec<(PathBuf, u64, u64)>,
    pub network: Option<ProxyEndpoint>,
    /// Every protected entry wherever it lies, and every one of them that does not exist:
    /// `read_only` and `absent_must_stay` are the ones under a write root, recomputed when
    /// widening adds a root, so a widened root above a protected entry never lifts it.
    protected: Vec<ReadOnly>,
    protected_absent: Vec<PathBuf>,
    /// `Some(roots)` when the builder could not tell what to protect (a link chain it cannot
    /// follow, an unreadable hook directory, a path it cannot expand): the scope gets no write
    /// roots and widening grants none. `roots` are the write roots it would have had, which
    /// its protected entries are still listed under.
    withheld: Option<Vec<PathBuf>>,
}

/// The entries every git directory the lead can write keeps read-only.
const GIT_DIR_SUBPATHS: [&str; 3] = ["hooks", "modules", "worktrees"];
const GIT_DIR_LITERALS: [&str; 3] = ["config", "config.worktree", "commondir"];
/// The read-only files of the project root's own per-worktree directory.
const WORKTREE_LITERALS: [&str; 3] = ["commondir", "gitdir", "config.worktree"];
/// Git's own include depth limit.
const MAX_INCLUDE_DEPTH: usize = 10;

impl ScopePolicy {
    fn empty(kind: ScopeKind) -> Self {
        ScopePolicy {
            kind,
            read: vec![],
            write: vec![],
            read_only: vec![],
            ancestors: vec![],
            masks: vec![],
            mask_roots: vec![],
            fixed_denies: vec![],
            absent_must_stay: vec![],
            git_entry_id: vec![],
            network: None,
            protected: vec![],
            protected_absent: vec![],
            withheld: None,
        }
    }

    /// Whether the builder withheld every write root because it could not tell what to
    /// protect; widening then grants no write either.
    pub fn writes_withheld(&self) -> bool {
        self.withheld.is_some()
    }

    /// A sidekick's scope: it writes `task_dir`, reads that, the harness repo's `objects/`
    /// and the shared set, and the whole `work/.git` is read-only. `kind`'s task comes from
    /// the directory's name (`t<N>`); a caller with another layout sets `kind` itself.
    pub fn sidekick(
        task_dir: &Path,
        harness_objects: &Path,
        shared: &SharedReads,
        masks: Vec<PathBuf>,
        fixed: &FixedDenies,
    ) -> ScopePolicy {
        let task = dir_name(task_dir)
            .and_then(|n| n.parse().ok())
            .unwrap_or(TaskId(u32::MAX));
        Self::run_dir_scope(
            ScopeKind::Sidekick { task },
            task_dir,
            harness_objects,
            shared,
            masks,
            fixed,
        )
    }

    /// A gate run's scope, `<tasks root>/<session>/.gates/<n>/`, shaped as a sidekick's.
    pub fn gate(
        run_dir: &Path,
        harness_objects: &Path,
        shared: &SharedReads,
        masks: Vec<PathBuf>,
        fixed: &FixedDenies,
    ) -> ScopePolicy {
        let n = dir_name(run_dir)
            .and_then(|n| n.parse().ok())
            .unwrap_or(u32::MAX);
        Self::run_dir_scope(
            ScopeKind::Gate { n },
            run_dir,
            harness_objects,
            shared,
            masks,
            fixed,
        )
    }

    fn run_dir_scope(
        kind: ScopeKind,
        dir: &Path,
        harness_objects: &Path,
        shared: &SharedReads,
        masks: Vec<PathBuf>,
        fixed: &FixedDenies,
    ) -> ScopePolicy {
        let mut s = Self::empty(kind);
        s.fixed_denies = fixed.all();
        s.masks = sorted(masks.iter().flat_map(|m| deny_forms(m)));
        s.masks.extend(shared.toolchain_denies.iter().cloned());
        // A directory that cannot be resolved, or lies in a home secret, gets no roots.
        let Some(dir) = canonical(dir).filter(|d| !fixed.in_secret(d)) else {
            s.withheld = Some(vec![]);
            s.finish();
            return s;
        };
        s.write = vec![dir.clone()];
        s.read = vec![dir.clone()];
        s.read
            .extend(canonical(harness_objects).filter(|o| !fixed.in_secret(o)));
        s.add_shared(shared);
        s.protected = deny_forms(&dir.join("work/.git"))
            .into_iter()
            .map(ReadOnly::Subpath)
            .collect();
        s.mask_roots = vec![dir];
        s.mask_roots.extend(s.allowed_read_paths(shared));
        s.add_fixed_read_only(fixed);
        s.finish();
        s
    }

    /// The lead's scope (Ruling S15): it writes the project root, the overlay's write roots
    /// and, for a linked worktree, the common and per-worktree git directories, and keeps
    /// the git entries read-only. Reads `.git` entries and hook directories from disk to
    /// resolve their links and records the tamper baseline.
    pub fn lead(inputs: &LeadScopeInputs, shared: &SharedReads, fixed: &FixedDenies) -> Self {
        let mut s = Self::empty(ScopeKind::Lead);
        s.fixed_denies = fixed.all();
        s.masks = sorted(inputs.masks.iter().flat_map(|m| deny_forms(m)));
        s.masks.extend(shared.toolchain_denies.iter().cloned());

        let Some(root) = canonical(&inputs.project_root).filter(|r| !fixed.in_secret(r)) else {
            s.withheld = Some(vec![]);
            s.finish();
            return s;
        };
        let mut write = vec![root.clone()];
        let takeovers: Vec<PathBuf> = inputs
            .write_roots
            .iter()
            .filter_map(|w| canonical(w))
            .filter(|w| !fixed.in_secret(w))
            .collect();
        write.extend(takeovers.iter().cloned());
        if let Some(g) = &inputs.git_dirs
            && let Some(wt) = &g.worktree
        {
            write.extend(canonical(&g.common).filter(|c| !fixed.in_secret(c)));
            write.extend(canonical(wt).filter(|w| !fixed.in_secret(w)));
        }
        s.write = sorted(write);
        s.read = s.write.clone();
        s.add_shared(shared);

        // A relative input is the work tree's, as git reads a relative `core.hooksPath`; a
        // leading `~` is home's. `None` for a form git expands that the builder cannot.
        let input = |p: &Path| match p.to_str() {
            Some(t) => expand_git_path(t, &inputs.home).map(|e| inputs.project_root.join(e)),
            None => Some(inputs.project_root.join(p)),
        };
        let mut ro: Vec<ReadOnly> = Vec::new();
        let mut absent: Vec<PathBuf> = Vec::new();
        // Set when the builder cannot tell what to protect: a protected path's links cannot
        // be followed, a hook directory cannot be listed, or an input cannot be expanded.
        // The scope then gets no write roots, and widening grants none.
        let mut unresolved = false;
        let mut cannot_tell = false;
        // A protected path: read-only in its as-found and resolved forms, and listed as
        // must-stay-absent when it does not exist. A link that does not resolve (yet) is
        // followed to where it would lead, which the platform checks once it exists.
        let mut protect = |p: &Path, make: fn(PathBuf) -> ReadOnly, ro: &mut Vec<ReadOnly>| {
            if !p.is_absolute() {
                unresolved = true;
                return;
            }
            for f in deny_forms(p) {
                ro.push(make(f));
            }
            if std::fs::symlink_metadata(p).is_err() {
                absent.push(deny_form(p));
            }
            match resolve_through(p) {
                Some(r) => {
                    if std::fs::symlink_metadata(&r).is_err() {
                        absent.push(r.clone());
                    }
                    ro.push(make(r));
                }
                None => unresolved = true,
            }
        };

        for t in &takeovers {
            protect(&t.join(".git"), ReadOnly::Subpath, &mut ro);
        }
        match &inputs.git_dirs {
            Some(g) => {
                for dir in [Some(&g.common), g.worktree.as_ref()].into_iter().flatten() {
                    let dir = deny_form(dir);
                    let own_worktree = g.worktree.as_ref().is_some_and(|w| deny_form(w) == dir);
                    if own_worktree {
                        for name in WORKTREE_LITERALS {
                            protect(&dir.join(name), ReadOnly::Literal, &mut ro);
                        }
                        continue;
                    }
                    for name in GIT_DIR_SUBPATHS {
                        protect(&dir.join(name), ReadOnly::Subpath, &mut ro);
                    }
                    for name in GIT_DIR_LITERALS {
                        protect(&dir.join(name), ReadOnly::Literal, &mut ro);
                    }
                    // Every link inside `hooks/` (itself perhaps a link), and its target.
                    match links_in(&dir.join("hooks")) {
                        Some(links) => {
                            for link in links {
                                protect(&link, ReadOnly::Subpath, &mut ro);
                            }
                        }
                        None => cannot_tell = true,
                    }
                }
                let entry_kind = if g.entry_is_file {
                    ReadOnly::Literal
                } else {
                    ReadOnly::GitEntry
                };
                protect(&g.entry, entry_kind, &mut ro);
                let mut ids = vec![deny_form(&g.entry)];
                if g.worktree.is_some() {
                    ids.push(deny_form(&g.common));
                }
                for id in ids {
                    if let Ok(m) = std::fs::symlink_metadata(&id) {
                        s.git_entry_id.push((id, m.dev(), m.ino()));
                    }
                }
            }
            None => protect(&root.join(".git"), ReadOnly::Subpath, &mut ro),
        }
        let protected_inputs = inputs
            .hooks_path
            .iter()
            .chain(&inputs.git_targets)
            .chain(&inputs.nested_git)
            .chain(&inputs.missing);
        for p in protected_inputs {
            match input(p) {
                Some(p) => protect(&p, ReadOnly::Subpath, &mut ro),
                None => cannot_tell = true,
            }
        }

        // The git user config and its includes, each protected as a hook is: read-only in
        // every form, its dangling link's target too, and must-stay-absent when absent.
        let (config_paths, config_unresolved) =
            git_config_reads(&inputs.git_config_reads, &inputs.home);
        for c in &config_paths {
            protect(c, ReadOnly::Subpath, &mut ro);
        }
        unresolved |= config_unresolved || cannot_tell;
        // An include that points into a fixed deny never opens it.
        let config_reads: Vec<PathBuf> = sorted(config_paths.iter().flat_map(|c| deny_forms(c)))
            .into_iter()
            .filter(|c| !s.fixed_denies.iter().any(|d| c.starts_with(d)))
            .collect();
        s.read.extend(config_reads.iter().cloned());

        s.protected = ro;
        s.protected_absent = absent;
        let roots = s.write.clone();
        if unresolved {
            s.withheld = Some(std::mem::take(&mut s.write));
        }
        s.mask_roots = roots;
        s.mask_roots.extend(s.allowed_read_paths(shared));
        s.mask_roots.extend(config_reads);
        s.add_fixed_read_only(fixed);
        s.finish();
        s
    }

    fn allowed_read_paths(&self, shared: &SharedReads) -> Vec<PathBuf> {
        shared
            .read_paths
            .iter()
            .filter(|p| !self.fixed_denies.iter().any(|d| p.starts_with(d)))
            .cloned()
            .collect()
    }

    /// The shared roots, without any root inside a fixed deny: a read root more specific
    /// than the deny would otherwise open it (a toolchain root linked into a home secret).
    fn add_shared(&mut self, shared: &SharedReads) {
        let roots: Vec<PathBuf> = shared
            .roots()
            .filter(|p| !self.fixed_denies.iter().any(|d| p.starts_with(d)))
            .cloned()
            .collect();
        self.read.extend(roots);
    }

    fn add_fixed_read_only(&mut self, fixed: &FixedDenies) {
        self.protected
            .extend(fixed.read_only.iter().cloned().map(ReadOnly::Subpath));
    }

    /// Sorts every list and recomputes `read_only`, `absent_must_stay` and `ancestors` from
    /// the protected entries and the write roots (the withheld ones included).
    fn finish(&mut self) {
        self.read = sorted(std::mem::take(&mut self.read));
        self.write = sorted(std::mem::take(&mut self.write));
        self.protected = sorted(std::mem::take(&mut self.protected));
        self.protected_absent = sorted(std::mem::take(&mut self.protected_absent));
        self.masks = sorted(std::mem::take(&mut self.masks));
        self.mask_roots = sorted(std::mem::take(&mut self.mask_roots));
        self.fixed_denies = sorted(std::mem::take(&mut self.fixed_denies));
        let reach: Vec<PathBuf> = self
            .write
            .iter()
            .chain(self.withheld.iter().flatten())
            .cloned()
            .collect();
        let under = |p: &Path| reach.iter().any(|w| p.starts_with(w));
        // Only entries a write root can reach need to be read-only.
        self.read_only = self
            .protected
            .iter()
            .filter(|r| under(r.path()))
            .cloned()
            .collect();
        self.absent_must_stay = self
            .protected_absent
            .iter()
            .filter(|a| under(a))
            .cloned()
            .collect();
        let guarded = self
            .read_only
            .iter()
            .map(ReadOnly::path)
            .chain(self.masks.iter().map(PathBuf::as_path))
            .chain(self.fixed_denies.iter().map(PathBuf::as_path))
            .chain(self.absent_must_stay.iter().map(PathBuf::as_path));
        let mut ancestors = BTreeSet::new();
        for e in guarded {
            for w in &reach {
                if e == w || !e.starts_with(w) {
                    continue;
                }
                for a in e.ancestors().skip(1) {
                    if a == w.as_path() {
                        break;
                    }
                    ancestors.insert(a.to_path_buf());
                }
            }
        }
        self.ancestors = ancestors.into_iter().collect();
    }

    /// Whether `path` (canonical) is masked: under a mask, or a `.env`-family name below a
    /// mask root.
    fn masked(&self, path: &Path) -> bool {
        self.masks.iter().any(|m| path.starts_with(m))
            || self.mask_roots.iter().any(|r| {
                path.strip_prefix(r).is_ok_and(|rest| {
                    rest.components()
                        .any(|c| is_env_name(&c.as_os_str().to_string_lossy()))
                })
            })
    }

    /// Whether a sandboxed command can read `path` (canonical).
    pub fn readable(&self, path: &Path) -> bool {
        if self.masked(path) {
            return false;
        }
        let allow = longest(self.read.iter().chain(&self.write), path);
        let deny = longest(self.fixed_denies.iter(), path);
        allow.is_some_and(|a| deny.is_none_or(|d| a > d))
    }

    /// Whether a sandboxed command can create, change, rename or remove `path` (canonical).
    pub fn writable(&self, path: &Path) -> bool {
        if self.masked(path) || self.ancestors.iter().any(|a| a == path) {
            return false;
        }
        let mut subpaths = Vec::new();
        for r in &self.read_only {
            match r {
                ReadOnly::Subpath(p) => subpaths.push(p),
                ReadOnly::Literal(p) | ReadOnly::GitEntry(p) if p == path => return false,
                _ => {}
            }
        }
        let allow = longest(self.write.iter(), path);
        let deny = longest(self.fixed_denies.iter().chain(subpaths), path);
        allow.is_some_and(|a| deny.is_none_or(|d| a > d))
    }

    /// Whether widening may never add `path` for reading: masked or under a fixed deny.
    pub(crate) fn read_protected(&self, path: &Path) -> bool {
        self.masked(path) || self.fixed_denies.iter().any(|d| path.starts_with(d))
    }

    /// Whether widening may never add `path` for writing: also inside a protected entry
    /// (under a write root or not), one of the literals or ancestors, or any path at all when
    /// the scope's writes are withheld.
    pub(crate) fn write_protected(&self, path: &Path) -> bool {
        self.withheld.is_some()
            || self.read_protected(path)
            || self.ancestors.iter().any(|a| a == path)
            || self.protected.iter().any(|r| match r {
                ReadOnly::Subpath(p) => path.starts_with(p),
                ReadOnly::Literal(p) | ReadOnly::GitEntry(p) => p == path,
            })
    }

    /// Widens the scope by a person's approval (Ruling S21): each path in `widen` joins the
    /// reads or the writes, `masks` (the mask walk under the widened roots) join the masks,
    /// and the widened roots become mask roots. A path a mask, a fixed deny or a read-only
    /// entry covers, or one that no longer resolves to itself, is not widened; those are
    /// returned.
    pub fn widen(&mut self, widen: &Widen, masks: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut refused = Vec::new();
        let resolved = |p: &PathBuf| canonical(p).filter(|c| c == p);
        for p in &widen.read {
            match resolved(p) {
                Some(c) if !self.read_protected(&c) => {
                    self.read.push(c.clone());
                    self.mask_roots.push(c);
                }
                _ => refused.push(p.clone()),
            }
        }
        for p in &widen.write {
            match resolved(p) {
                Some(c) if !self.write_protected(&c) => {
                    self.write.push(c.clone());
                    self.read.push(c.clone());
                    self.mask_roots.push(c);
                }
                _ => refused.push(p.clone()),
            }
        }
        self.masks.extend(masks.iter().flat_map(|m| deny_forms(m)));
        self.finish();
        refused
    }
}

/// The length of the longest entry of `roots` holding `path`.
fn longest<'a>(roots: impl Iterator<Item = &'a PathBuf>, path: &Path) -> Option<usize> {
    roots
        .filter(|r| path.starts_with(r))
        .map(|r| r.components().count())
        .max()
}

fn dir_name(p: &Path) -> Option<&str> {
    p.file_name()?.to_str()
}

fn sorted<T: Ord>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    items
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// `p` canonicalised for comparison with what the platform checks: the longest existing
/// ancestor resolved through its links, the rest appended. `None` when `p` is relative, holds
/// a control character, has `.` or `..` in the part that does not exist, or meets an entry
/// that exists but cannot be resolved (a dangling link, a loop, no permission).
pub fn canonical(p: &Path) -> Option<PathBuf> {
    if !p.is_absolute() || p.to_string_lossy().chars().any(char::is_control) {
        return None;
    }
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cur = p;
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            return Some(rest.iter().rev().fold(c, |acc, n| acc.join(n)));
        }
        if std::fs::symlink_metadata(cur).is_ok() {
            return None;
        }
        match cur.components().next_back() {
            Some(Component::Normal(name)) => rest.push(name),
            _ => return None,
        }
        cur = cur.parent()?;
    }
}

/// The form a deny-side path takes: canonical where it resolves, otherwise lexically
/// normalised as written, since dropping a deny would widen the scope.
fn deny_form(p: &Path) -> PathBuf {
    canonical(p).unwrap_or_else(|| normalize(p))
}

/// A protected entry's forms: the entry itself (its parent resolved, so a link is
/// protected as a link) and, when they differ, what it resolves to and, for a link that does
/// not resolve (yet), where it would lead ([`resolve_through`]).
fn deny_forms(p: &Path) -> Vec<PathBuf> {
    let own = match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) => deny_form(parent).join(name),
        _ => deny_form(p),
    };
    let mut forms = vec![own];
    for f in [Some(deny_form(p)), resolve_through(p)]
        .into_iter()
        .flatten()
    {
        if !forms.contains(&f) {
            forms.push(f);
        }
    }
    forms
}

/// A path-valued git setting as git expands it (`interpolate_path`): a leading `~` or
/// `~/` is home. `None` for the forms the builder cannot expand: `~user/` and
/// `%(prefix)/`.
fn expand_git_path(text: &str, home: &Path) -> Option<PathBuf> {
    if let Some(rest) = text.strip_prefix('~') {
        if !(rest.is_empty() || rest.starts_with('/')) {
            return None;
        }
        return Some(home.join(rest.trim_start_matches('/')));
    }
    if text.starts_with("%(prefix)/") {
        return None;
    }
    Some(PathBuf::from(text))
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// How many links [`resolve_through`] follows, as Linux's `MAXSYMLINKS`.
const MAX_LINK_HOPS: usize = 40;

/// `p` resolved as the platform will resolve it once every entry on the way exists:
/// [`canonical`], except that a link that does not resolve is followed through its text
/// (relative to the link's directory) to where it would lead. `None` when that cannot be
/// done: `p` relative or holding a control character, a loop or more than
/// [`MAX_LINK_HOPS`] links, `.` or `..` past a missing entry, or an entry that exists but
/// is neither resolvable nor a link (no permission).
fn resolve_through(p: &Path) -> Option<PathBuf> {
    let mut cur = p.to_path_buf();
    for _ in 0..=MAX_LINK_HOPS {
        if let Some(c) = canonical(&cur) {
            return Some(c);
        }
        if !cur.is_absolute() || cur.to_string_lossy().chars().any(char::is_control) {
            return None;
        }
        // The deepest entry on the way that exists: a link that does not resolve.
        let mut rest = Vec::new();
        let mut at = cur.as_path();
        while std::fs::symlink_metadata(at).is_err() {
            rest.push(at.file_name()?.to_owned());
            at = at.parent()?;
        }
        if !std::fs::symlink_metadata(at).is_ok_and(|m| m.file_type().is_symlink()) {
            return None;
        }
        let text = std::fs::read_link(at).ok()?;
        let next = at.parent()?.join(text);
        cur = rest.iter().rev().fold(next, |acc, n| acc.join(n));
    }
    None
}

/// The links inside the directory `hooks` (itself perhaps a link). `None` when it exists
/// but cannot be listed, so its links are unknown.
fn links_in(hooks: &Path) -> Option<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(hooks) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(vec![]),
        // Not a directory: git runs no hook from it.
        Err(_) if std::fs::metadata(hooks).is_ok_and(|m| !m.is_dir()) => return Some(vec![]),
        Err(_) => return None,
    };
    let mut links = Vec::new();
    for e in entries {
        let e = e.ok()?;
        if e.file_type().ok()?.is_symlink() {
            links.push(e.path());
        }
    }
    Some(links)
}

/// The git user config reads and the targets of their `include.path` and `includeIf`
/// paths, followed to git's depth limit, each as found (a directory read,
/// `$XDG_CONFIG_HOME/git/`, also yields its `config` file). The flag is set when an include
/// names a path the builder cannot expand (`~user/`, `%(prefix)/`).
fn git_config_reads(reads: &[PathBuf], home: &Path) -> (Vec<PathBuf>, bool) {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut unresolved = false;
    let mut queue: Vec<(PathBuf, usize)> = reads.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((p, depth)) = queue.pop() {
        let forms = deny_forms(&p);
        if forms.iter().all(|f| seen.contains(f)) {
            continue;
        }
        seen.extend(forms);
        out.push(p.clone());
        if depth >= MAX_INCLUDE_DEPTH {
            continue;
        }
        let file = if std::fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
            p.join("config")
        } else {
            p.clone()
        };
        if file != p {
            out.push(file.clone());
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        // A relative include is relative to the file as git found it; resolve it against
        // both the as-found and the resolved directory, so neither reading is missed.
        let dirs: Vec<PathBuf> = deny_forms(&file)
            .iter()
            .filter_map(|f| f.parent().map(Path::to_path_buf))
            .chain(file.parent().map(Path::to_path_buf))
            .collect();
        for inc in include_paths(&text) {
            let Some(target) = expand_git_path(&inc, home) else {
                unresolved = true;
                continue;
            };
            let targets: Vec<PathBuf> = if target.is_absolute() {
                vec![target]
            } else {
                dirs.iter().map(|d| d.join(&target)).collect()
            };
            queue.extend(targets.into_iter().map(|t| (t, depth + 1)));
        }
    }
    (out, unresolved)
}

/// The `path` values of `[include]` and `[includeIf "…"]` sections, read with git's own
/// syntax (`config.c`): a key may follow its section header on the same line, `#` and `;`
/// start a comment outside quotes, `"` toggles quoting, `\\`, `\"`, `\t`, `\n` and `\b`
/// are escapes, a backslash before a newline continues the value, and unquoted whitespace
/// (space, tab, carriage return) is dropped at the ends and kept as itself inside, as git
/// 2.54 does. A leading UTF-8 byte order mark is skipped. A line git would reject yields
/// no value.
fn include_paths(text: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n");
    let mut chars = text.chars().peekable();
    let mut in_include = false;
    let mut out = Vec::new();
    let skip_line = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
        for c in chars.by_ref() {
            if c == '\n' {
                break;
            }
        }
    };
    while let Some(&c) = chars.peek() {
        if c.is_ascii_whitespace() {
            chars.next();
        } else if c == '#' || c == ';' {
            skip_line(&mut chars);
        } else if c == '[' {
            chars.next();
            let mut name = String::new();
            while let Some(c) = chars.next_if(|c| *c != ']' && !c.is_ascii_whitespace()) {
                name.push(c);
            }
            in_include =
                name.eq_ignore_ascii_case("include") || name.eq_ignore_ascii_case("includeif");
            // A subsection: `"…"` with `\` escapes, then `]`.
            let mut quoted = false;
            while let Some(c) = chars.next() {
                match c {
                    '\\' if quoted => {
                        chars.next();
                    }
                    '"' => quoted = !quoted,
                    ']' if !quoted => break,
                    '\n' => break,
                    _ => {}
                }
            }
        } else if c.is_ascii_alphabetic() {
            let mut key = String::new();
            while let Some(&c) = chars.peek() {
                if !(c.is_ascii_alphanumeric() || c == '-') {
                    break;
                }
                key.push(c);
                chars.next();
            }
            while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
            if chars.next_if_eq(&'=').is_none() {
                // A bare boolean key, or a line git rejects.
                skip_line(&mut chars);
                continue;
            }
            let value = config_value(&mut chars);
            if in_include
                && key.eq_ignore_ascii_case("path")
                && let Some(v) = value.filter(|v| !v.is_empty())
            {
                out.push(v);
            }
        } else {
            skip_line(&mut chars);
        }
    }
    out
}

/// One config value, from after its `=` through the end of its (perhaps continued) line, as
/// git's `parse_value` reads it. `None` for an unknown escape or an unclosed quote.
fn config_value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    let mut v = String::new();
    let mut space = String::new();
    let (mut quote, mut comment, mut bad) = (false, false, false);
    loop {
        let c = chars.next().unwrap_or('\n');
        if c == '\n' {
            return (!quote && !bad).then_some(v);
        }
        if comment {
            continue;
        }
        // Git's `isspace`: a form feed or a vertical tab is part of the value.
        if matches!(c, ' ' | '\t' | '\r') && !quote {
            if !v.is_empty() {
                space.push(c);
            }
            continue;
        }
        if !quote && (c == '#' || c == ';') {
            comment = true;
            continue;
        }
        v.push_str(&space);
        space.clear();
        match c {
            '\\' => match chars.next().unwrap_or('\n') {
                // A continuation, which git takes even past the end of the text.
                '\n' => {}
                't' => v.push('\t'),
                'n' => v.push('\n'),
                'b' => v.push('\u{8}'),
                e @ ('\\' | '"') => v.push(e),
                _ => {
                    // git rejects the file; read on to the end of the line.
                    bad = true;
                    comment = true;
                }
            },
            '"' => quote = !quote,
            _ => v.push(c),
        }
    }
}
