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
//!
//! Known gaps: links inside a fixed-deny or read-only directory (the Claude directory,
//! Fusor's directory, a home secret directory such as `~/.ssh`) are not followed, as those
//! inside a hook directory are, so their targets keep whatever access their own location
//! gives; and hard links are not detected at all, so a hook or git config file hard-linked to
//! a path under a write root can be rewritten through that path.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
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
    /// Every entry above as given, before it was resolved: the scopes pin the links on the
    /// way to each, and list each one that does not exist ([`Guard::deny`]).
    given: Vec<PathBuf>,
}

impl FixedDenies {
    pub fn new(home: &Path, fusor_dir: &Path, claude_dir: &Path, tasks_dir: &Path) -> Self {
        let mut given = home_secret_paths(home);
        given.push(claude_dir.join(".credentials.json"));
        let secrets = sorted(given.iter().flat_map(|p| deny_forms(p)));
        given.extend([fusor_dir, tasks_dir, claude_dir].map(Path::to_path_buf));
        FixedDenies {
            secrets,
            fusor_dir: deny_form(fusor_dir),
            tasks_dir: deny_form(tasks_dir),
            read_only: deny_forms(claude_dir),
            given,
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
    /// Protected entries still absent, or not directories, after Ruling S46's creation
    /// attempt. Each is protected as any other entry is, by what `lstat` finds there: absent,
    /// it is in `absent_must_stay`; a link (dangling or not), in `links_must_stay`, with where
    /// it leads protected by the same rule; a file where a directory belongs, read-only.
    pub missing: Vec<PathBuf>,
}

/// What one sandboxed command may reach. Every list is sorted and holds canonical paths
/// (a path that does not exist yet: its longest existing ancestor canonicalised, the rest
/// appended). See the module documentation for how the lists combine.
///
/// Every protected path, and every link on the way to a protected entry, a fixed deny or a
/// mask (the entry itself, a link in the middle of a chain, a linked directory above it), is
/// in one of three states, decided by `lstat` when the scope is built:
///
/// 1. `lstat` fails: it is in `absent_must_stay` (and in `read_only`, for macOS).
/// 2. It is a link: it is in `links_must_stay` with its text, and a [`ReadOnly::Literal`],
///    never a [`ReadOnly::Subpath`] or [`ReadOnly::GitEntry`]. Where it leads is protected by
///    the same rule.
/// 3. Anything else: it is in `read_only`, to be bound.
///
/// What "cannot be replaced or repointed" rests on differs by platform. On macOS every
/// `read_only` entry, a link's literal and an absent path included, is denied writes by the
/// profile. On Linux the layer binds only state-3 entries (a bind on a link path would follow
/// the link, so it never binds one, and it cannot bind a path that does not exist); a state-1
/// or state-2 path under a write root is ordinary in its writable parent, and is caught after
/// the fact by the lead's tamper check, which verifies both `absent_must_stay` and
/// `links_must_stay` after every command. Sidekick and gate scopes have no tamper check.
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
    /// Part of the lead's tamper-check baseline: the protected paths, fixed denies and masks
    /// under a write root (or where it leads, for a link) for which `lstat` failed when the
    /// scope was built. Its single meaning: `lstat` must still fail on each after every
    /// command. `lstat` follows the links in a path's directories, so creating where a
    /// pinned dangling link leads is caught.
    pub absent_must_stay: Vec<PathBuf>,
    /// The rest of the lead's tamper-check baseline: every link under a write root on the
    /// way to a protected entry, a fixed deny or a mask, with its `readlink` text. Each must
    /// still be a link with exactly this text after every command. A loop's links are listed
    /// here too.
    pub links_must_stay: Vec<(PathBuf, PathBuf)>,
    /// The other part: each `.git` entry's device and inode.
    pub git_entry_id: Vec<(PathBuf, u64, u64)>,
    pub network: Option<ProxyEndpoint>,
    /// Every protected entry wherever it lies, every one of them that does not exist, and
    /// every pinned link: `read_only`, `absent_must_stay` and `links_must_stay` are the ones
    /// under a write root (withheld roots included), recomputed when widening adds a root,
    /// so a widened root above a protected entry never lifts it.
    protected: Vec<ReadOnly>,
    protected_absent: Vec<PathBuf>,
    protected_links: Vec<(PathBuf, PathBuf)>,
    /// `Some(roots)` when the builder could not tell what to protect (a link chain it cannot
    /// follow, an entry on the way it cannot look at, an unreadable hook directory or git
    /// config file, a config line it does not fully understand, a path it cannot expand):
    /// the scope gets no write roots and widening grants none. `roots` are the write roots it would have had, which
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
            links_must_stay: vec![],
            git_entry_id: vec![],
            network: None,
            protected: vec![],
            protected_absent: vec![],
            protected_links: vec![],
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
        let mut g = Guard::default();
        g.deny_all(&masks, shared, fixed);
        // A directory that cannot be resolved, or lies in a home secret, gets no roots.
        let Some(dir) = canonical(dir).filter(|d| !fixed.in_secret(d)) else {
            s.withheld = Some(vec![]);
            s.take(g);
            s.add_fixed_read_only(fixed);
            s.finish();
            return s;
        };
        s.write = vec![dir.clone()];
        s.read = vec![dir.clone()];
        s.read
            .extend(canonical(harness_objects).filter(|o| !fixed.in_secret(o)));
        s.add_shared(shared);
        g.protect(&dir.join("work/.git"), ReadOnly::Subpath);
        let unresolved = g.unresolved;
        s.take(g);
        if unresolved {
            s.withheld = Some(std::mem::take(&mut s.write));
        }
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

        let mut g = Guard::default();
        g.deny_all(&inputs.masks, shared, fixed);
        let Some(root) = canonical(&inputs.project_root).filter(|r| !fixed.in_secret(r)) else {
            s.withheld = Some(vec![]);
            s.take(g);
            s.add_fixed_read_only(fixed);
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
        let input = |p: &Path| {
            expand_git_path(p.as_os_str(), &inputs.home).map(|e| inputs.project_root.join(e))
        };
        for t in &takeovers {
            g.protect(&t.join(".git"), ReadOnly::Subpath);
        }
        match &inputs.git_dirs {
            Some(gd) => {
                for dir in [Some(&gd.common), gd.worktree.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    let dir = deny_form(dir);
                    let own_worktree = gd.worktree.as_ref().is_some_and(|w| deny_form(w) == dir);
                    if own_worktree {
                        for name in WORKTREE_LITERALS {
                            g.protect(&dir.join(name), ReadOnly::Literal);
                        }
                        continue;
                    }
                    for name in GIT_DIR_SUBPATHS {
                        g.protect(&dir.join(name), ReadOnly::Subpath);
                    }
                    for name in GIT_DIR_LITERALS {
                        g.protect(&dir.join(name), ReadOnly::Literal);
                    }
                    // Every link inside `hooks/` (itself perhaps a link), and its target.
                    g.protect_links_in(&dir.join("hooks"));
                }
                let entry_kind = if gd.entry_is_file {
                    ReadOnly::Literal
                } else {
                    ReadOnly::GitEntry
                };
                g.protect(&gd.entry, entry_kind);
                let mut ids = vec![deny_form(&gd.entry)];
                if gd.worktree.is_some() {
                    ids.push(deny_form(&gd.common));
                }
                for id in ids {
                    if let Ok(m) = std::fs::symlink_metadata(&id) {
                        s.git_entry_id.push((id, m.dev(), m.ino()));
                    }
                }
            }
            None => g.protect(&root.join(".git"), ReadOnly::Subpath),
        }
        // The effective `core.hooksPath`, and every link inside it, as for `<gitdir>/hooks`.
        if let Some(h) = &inputs.hooks_path {
            match input(h) {
                Some(h) => {
                    g.protect(&h, ReadOnly::Subpath);
                    g.protect_links_in(&h);
                }
                None => g.unresolved = true,
            }
        }
        for p in inputs.git_targets.iter().chain(&inputs.nested_git) {
            match input(p) {
                Some(p) => g.protect(&p, ReadOnly::Subpath),
                None => g.unresolved = true,
            }
        }
        // A `missing` entry is protected as any other: listed by what `lstat` finds there.
        for p in &inputs.missing {
            match input(p) {
                Some(p) => g.protect(&p, ReadOnly::Subpath),
                None => g.unresolved = true,
            }
        }

        // The git user config and its includes, each protected as a hook is: read-only in
        // every form, its dangling link's target too, and must-stay-absent when absent.
        let (config_paths, config_unresolved) =
            git_config_reads(&inputs.git_config_reads, &inputs.home);
        for c in &config_paths {
            g.protect(c, ReadOnly::Subpath);
        }
        let unresolved = g.unresolved || config_unresolved;
        // An include that points into a fixed deny never opens it.
        let config_reads: Vec<PathBuf> = sorted(config_paths.iter().flat_map(|c| deny_forms(c)))
            .into_iter()
            .filter(|c| !s.fixed_denies.iter().any(|d| c.starts_with(d)))
            .collect();
        s.read.extend(config_reads.iter().cloned());

        s.take(g);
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

    /// The Claude directory, read-only; a link among its forms is a literal, never bound
    /// (`deny_all` has pinned it).
    fn add_fixed_read_only(&mut self, fixed: &FixedDenies) {
        self.protected
            .extend(fixed.read_only.iter().cloned().map(|p| {
                if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                    ReadOnly::Literal(p)
                } else {
                    ReadOnly::Subpath(p)
                }
            }));
    }

    /// Adds what a [`Guard`] collected to the protected entries.
    fn take(&mut self, g: Guard) {
        self.protected.extend(g.ro);
        self.protected_absent.extend(g.absent);
        self.protected_links.extend(g.links);
    }

    /// Sorts every list and recomputes `read_only`, `absent_must_stay`, `links_must_stay` and
    /// `ancestors` from
    /// the protected entries and the write roots (the withheld ones included).
    fn finish(&mut self) {
        self.read = sorted(std::mem::take(&mut self.read));
        self.write = sorted(std::mem::take(&mut self.write));
        self.protected = sorted(std::mem::take(&mut self.protected));
        self.protected_absent = sorted(std::mem::take(&mut self.protected_absent));
        self.protected_links = sorted(std::mem::take(&mut self.protected_links));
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
        self.links_must_stay = self
            .protected_links
            .iter()
            .filter(|(l, _)| under(l))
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
    /// returned. When a mask's links cannot be walked, nothing is widened and every path is
    /// returned.
    pub fn widen(&mut self, widen: &Widen, masks: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut g = Guard::default();
        for m in &masks {
            g.deny(m);
        }
        let walked = !g.unresolved;
        let mut refused = Vec::new();
        // Nothing resolves when a mask walk failed, so every path is refused below.
        let resolved = |p: &PathBuf| walked.then(|| canonical(p)).flatten().filter(|c| c == p);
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
        self.take(g);
        self.finish();
        refused
    }
}

/// The protected entries a builder collects, wherever they lie.
#[derive(Default)]
struct Guard {
    ro: Vec<ReadOnly>,
    absent: Vec<PathBuf>,
    links: Vec<(PathBuf, PathBuf)>,
    /// Set when the builder cannot tell what to protect: a protected path's links cannot be
    /// followed, a hook directory cannot be listed, or an input cannot be expanded. The
    /// scope then gets no write roots, and widening grants none.
    unresolved: bool,
}

impl Guard {
    /// A protected path, in its as-found and resolved forms, and every link on the way to it
    /// ([`Guard::list`]). A link that does not resolve (yet) is followed to where it would
    /// lead, which is protected by the same rule.
    fn protect(&mut self, p: &Path, make: fn(PathBuf) -> ReadOnly) {
        if !p.is_absolute() {
            self.unresolved = true;
            return;
        }
        for f in deny_forms(p) {
            self.list(f, make);
        }
        let (end, hops) = walk(p);
        self.pin_all(hops);
        match (resolve_through(p), end) {
            (Some(r), Ok(_)) => self.list(r, make),
            _ => self.unresolved = true,
        }
    }

    /// One form of a protected path, by `lstat`: absent, it is must-stay-absent; a link, it
    /// is pinned ([`Guard::pin`]), never bound; anything else is bound read-only. An absent
    /// form is read-only too, which macOS enforces on a path that does not exist.
    fn list(&mut self, f: PathBuf, make: fn(PathBuf) -> ReadOnly) {
        match std::fs::symlink_metadata(&f) {
            Err(_) => {
                self.absent.push(f.clone());
                self.ro.push(make(f));
            }
            Ok(m) if m.file_type().is_symlink() => self.pin(f),
            Ok(_) => self.ro.push(make(f)),
        }
    }

    /// A link that must stay a link with exactly its current text, and a
    /// [`ReadOnly::Literal`] so macOS denies writes to it. A link whose text cannot be read
    /// cannot be pinned, so the scope withholds writes.
    fn pin(&mut self, link: PathBuf) {
        match std::fs::read_link(&link) {
            Ok(text) => {
                self.links.push((link.clone(), text));
                self.ro.push(ReadOnly::Literal(link));
            }
            Err(_) => self.unresolved = true,
        }
    }

    fn pin_all(&mut self, links: Vec<PathBuf>) {
        for l in links {
            self.pin(l);
        }
    }

    /// A fixed deny or a mask, which the deny lists already cover: every link on the way to
    /// it, a loop's included, is pinned, and where it, or where it leads, does not exist it
    /// must stay absent. A deny whose links cannot be walked (a relative path, link text
    /// holding a control character, more than [`MAX_LINK_HOPS`] links, an entry on the way
    /// that cannot be looked at) leaves where it leads unknown, so the scope withholds its
    /// writes (Ruling S47); a loop is walked to its end, every link of it pinned.
    fn deny(&mut self, p: &Path) {
        if !p.is_absolute() {
            self.unresolved = true;
            return;
        }
        let (end, hops) = walk(p);
        self.pin_all(hops);
        let own = own_form(p);
        // A link here is the walk's first hop, already pinned.
        if std::fs::symlink_metadata(&own).is_err() {
            self.absent.push(own);
        }
        match end {
            Ok(r) => {
                if std::fs::symlink_metadata(&r).is_err() {
                    self.absent.push(r);
                }
            }
            Err(Stop::Loop) => {}
            Err(Stop::Unknown) => self.unresolved = true,
        }
    }

    /// The scope's masks, the toolchain credential denies and the fixed denies.
    fn deny_all(&mut self, masks: &[PathBuf], shared: &SharedReads, fixed: &FixedDenies) {
        for p in masks
            .iter()
            .chain(&shared.toolchain_denies)
            .chain(&fixed.given)
        {
            self.deny(p);
        }
    }

    /// Every link inside the hook directory `hooks` (itself perhaps a link), and its target.
    fn protect_links_in(&mut self, hooks: &Path) {
        match links_in(hooks) {
            Some(links) => {
                for link in links {
                    self.protect(&link, ReadOnly::Subpath);
                }
            }
            None => self.unresolved = true,
        }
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
    let mut forms = vec![own_form(p)];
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

/// `p` as itself: its directory in [`deny_form`], its name as written, so a link is the link.
fn own_form(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) => deny_form(parent).join(name),
        _ => deny_form(p),
    }
}

/// A path-valued git setting as git expands it (`interpolate_path`): a leading `~` or
/// `~/` is home. `None` for the forms the builder cannot expand: `~user/` and
/// `%(prefix)/`.
fn expand_git_path(text: &OsStr, home: &Path) -> Option<PathBuf> {
    let bytes = text.as_bytes();
    if let Some(rest) = bytes.strip_prefix(b"~") {
        if !(rest.is_empty() || rest.starts_with(b"/")) {
            return None;
        }
        let start = rest.iter().position(|b| *b != b'/').unwrap_or(rest.len());
        return Some(home.join(OsStr::from_bytes(&rest[start..])));
    }
    if bytes.starts_with(b"%(prefix)/") {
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
/// (relative to the link's directory) to where it would lead. `None` when [`walk`] cannot
/// follow it.
fn resolve_through(p: &Path) -> Option<PathBuf> {
    canonical(p).or_else(|| walk(p).0.ok())
}

/// Why [`walk`] could not tell where a path leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// It met a link again with the same path left to resolve: a loop, every link of which
    /// it has met.
    Loop,
    /// Anything else: the path relative or holding a control character, link text holding
    /// one, more than [`MAX_LINK_HOPS`] links, `..` past a missing entry, or an entry that
    /// cannot be looked at (no permission). Links past the stop are not known.
    Unknown,
}

/// `p` resolved one entry at a time, as the kernel resolves it: where it leads, and every
/// link met on the way (`p` itself, a linked directory above it, each link of a chain), each
/// as itself, its directory resolved. Past the first entry that does not exist the rest is
/// appended as written. Where it leads is a [`Stop`] when that cannot be done; the links met
/// before that are still returned (a link whose text holds a control character among them),
/// so a loop's links can be pinned.
fn walk(p: &Path) -> (Result<PathBuf, Stop>, Vec<PathBuf>) {
    let mut hops = Vec::new();
    let end = walk_into(p, &mut hops);
    (end, hops)
}

fn walk_into(p: &Path, hops: &mut Vec<PathBuf>) -> Result<PathBuf, Stop> {
    let control = |p: &Path| p.to_string_lossy().chars().any(char::is_control);
    if !p.is_absolute() || control(p) {
        return Err(Stop::Unknown);
    }
    // The components still to resolve, the next one last.
    let mut todo: Vec<OsString> = Vec::new();
    let push = |todo: &mut Vec<OsString>, p: &Path| {
        for c in p.components().rev() {
            match c {
                Component::Normal(n) => todo.push(n.to_owned()),
                Component::ParentDir => todo.push("..".into()),
                Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            }
        }
    };
    push(&mut todo, p);
    let mut done = PathBuf::from("/");
    let mut missing = false;
    // Each link met, with what was left to resolve after it: meeting one again is a loop.
    let mut met = BTreeSet::new();
    while let Some(c) = todo.pop() {
        if c == ".." {
            if missing {
                return Err(Stop::Unknown);
            }
            done.pop();
            continue;
        }
        let next = done.join(&c);
        if missing {
            done = next;
            continue;
        }
        match std::fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() => {
                if !met.insert((next.clone(), todo.clone())) {
                    return Err(Stop::Loop);
                }
                if hops.len() >= MAX_LINK_HOPS {
                    return Err(Stop::Unknown);
                }
                let text = std::fs::read_link(&next).map_err(|_| Stop::Unknown)?;
                // Pinned with its text before the walk stops on it.
                hops.push(next);
                if control(&text) {
                    return Err(Stop::Unknown);
                }
                if text.is_absolute() {
                    done = PathBuf::from("/");
                }
                push(&mut todo, &text);
            }
            Ok(_) => done = next,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                missing = true;
                done = next;
            }
            Err(_) => return Err(Stop::Unknown),
        }
    }
    Ok(done)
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
/// `$XDG_CONFIG_HOME/git/`, also yields its `config` file). Files are read as bytes, as git
/// reads them. The flag is set when the builder cannot tell what they include: a file that
/// exists but cannot be read, one [`include_paths`] does not fully understand, an include
/// past git's depth limit, or one that names a path the builder cannot expand (`~user/`,
/// `%(prefix)/`).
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
        let file = if std::fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
            p.join("config")
        } else {
            p.clone()
        };
        if file != p {
            out.push(file.clone());
        }
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            // Absent: git reads nothing, and the entry is must-stay-absent.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(_) => {
                unresolved = true;
                continue;
            }
        };
        let Some(includes) = include_paths(&String::from_utf8_lossy(&bytes)) else {
            unresolved = true;
            continue;
        };
        // Git dies on an include past its depth limit; the builder does not follow one.
        if depth >= MAX_INCLUDE_DEPTH && !includes.is_empty() {
            unresolved = true;
            continue;
        }
        // A relative include is relative to the file as git found it; resolve it against
        // both the as-found and the resolved directory, so neither reading is missed.
        let dirs: Vec<PathBuf> = deny_forms(&file)
            .iter()
            .filter_map(|f| f.parent().map(Path::to_path_buf))
            .chain(file.parent().map(Path::to_path_buf))
            .collect();
        for inc in includes {
            let Some(target) = expand_git_path(OsStr::new(&inc), home) else {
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
/// 2.54 does. A leading UTF-8 byte order mark is skipped.
///
/// `None` whenever the builder does not fully understand the file, so the caller withholds
/// writes rather than skip an include: a line git rejects (which makes git reject the whole
/// file), an include without a value or with an empty one, and an include value that was not
/// UTF-8 (`text` is decoded lossily, so it holds U+FFFD). A `[include "…"]` with a
/// subsection is read as an include too, which git does not: following more never protects
/// less.
fn include_paths(text: &str) -> Option<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n");
    let mut chars = text.chars().peekable();
    let mut in_include = false;
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            // Git's `isspace`: a form feed or a vertical tab is not.
            ' ' | '\t' | '\r' | '\n' => {}
            '#' | ';' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '[' => in_include = section_header(&mut chars)?,
            c if c.is_ascii_alphabetic() => {
                let mut key = String::from(c);
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '-') {
                    key.push(c);
                }
                while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
                let value = match chars.next() {
                    // A bare boolean key.
                    None | Some('\n') => None,
                    Some('=') => Some(config_value(&mut chars)?),
                    Some(_) => return None,
                };
                if in_include && key.eq_ignore_ascii_case("path") {
                    let v = value.filter(|v| !v.is_empty() && !v.contains('\u{fffd}'))?;
                    out.push(v);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A section header after its `[`, as git's `get_base_var` reads it: a name of letters,
/// digits, `-` and `.`, then `]`, or whitespace, a quoted subsection with `\` escapes and
/// `]` straight after. `Some(whether it is an include section)`; `None` for a header git
/// rejects.
fn section_header(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<bool> {
    let mut name = String::new();
    loop {
        match chars.next()? {
            ']' => break,
            ' ' | '\t' | '\r' => {
                loop {
                    match chars.next()? {
                        ' ' | '\t' | '\r' => {}
                        '"' => break,
                        _ => return None,
                    }
                }
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\n' => return None,
                        // The guard consumes the escaped character.
                        '\\' if chars.next()? == '\n' => return None,
                        _ => {}
                    }
                }
                if chars.next()? != ']' {
                    return None;
                }
                break;
            }
            c if c.is_ascii_alphanumeric() || c == '-' || c == '.' => name.push(c),
            _ => return None,
        }
    }
    if name.is_empty() {
        return None;
    }
    Some(name.eq_ignore_ascii_case("include") || name.eq_ignore_ascii_case("includeif"))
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
