//! The request-level snapshot source. No supervisor, task or integration ref is needed.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_config::{ConfigPaths, TrustState};
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, GitSha};
use fusor_secrets::Scanner;

use crate::capture::private;
use crate::fusorignore::SessionIgnore;
use crate::user_repo::{SourceRepo, classify};
use crate::walk::Dir;
use crate::{Caps, CaptureError, GitError, HarnessRepo, LandingLock, UserEnv, UserRepo};

mod edits;
mod recovery;

/// A path left out of a comparison still occupies its name in the live folder.
/// A directory entry stands for its entire subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Omission {
    GitMetadata,
    LandingStage,
    NestedRepository,
    Link,
    SpecialFile,
    Mount,
    Ignored,
    Converted,
    SecretName,
    SecretContent,
    Oversize,
    CaptureRefused,
    Changed,
}

// A committed capture may keep the base object in place of a live file.
// Carry the kind only. A flag's free text can contain sensitive data.
fn flag_omission(flag: &Flag) -> Option<(PathBuf, Omission)> {
    let (path, reason) = match flag {
        Flag::SecretName { path } => (path, Omission::SecretName),
        Flag::SecretContent { path, .. } => (path, Omission::SecretContent),
        Flag::Oversize { path } => (path, Omission::Oversize),
        Flag::CrossDevice { path } => (path, Omission::Mount),
        Flag::Symlink { path } => (path, Omission::Link),
        Flag::EmbeddedRepo { path } | Flag::Submodule { path } => {
            (path, Omission::NestedRepository)
        }
        Flag::Filtered { path, attr } if attr == crate::fusorignore::ATTR => {
            (path, Omission::Ignored)
        }
        Flag::Filtered { path, .. } => (path, Omission::Converted),
        Flag::CaptureRefused { path, .. } => (path, Omission::CaptureRefused),
        _ => return None,
    };
    Some((path.clone(), reason))
}

/// Why a path cannot be compared on each side. A later exclusion can hide
/// both sides of an earlier comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Withheld {
    pub before: Option<Omission>,
    pub after: Option<Omission>,
}

/// A request's visible changes and the limits of that comparison. The withheld
/// paths include omissions even when the trees agree. Their presence alone
/// cannot prove a change. Names may contain secrets and must stay local.
#[derive(Clone, PartialEq, Eq)]
pub struct SnapshotChanges {
    pub changes: Vec<FileChange>,
    pub withheld: BTreeMap<PathBuf, Withheld>,
}

impl std::fmt::Debug for SnapshotChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotChanges")
            .field("changes", &self.changes.len())
            .field("withheld", &self.withheld.len())
            .finish()
    }
}

/// Counts only. A path may itself contain a secret.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub entries: u64,
    pub bytes_read: u64,
    pub bytes_streamed: u64,
}

impl Progress {
    pub(crate) fn report(self, progress: &mut dyn FnMut(Self) -> bool) -> io::Result<()> {
        if !progress(self) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "snapshot cancelled",
            ));
        }
        Ok(())
    }
}

/// A pinned version of the live folder. Keep the reference while a request or
/// recovery might still need it. Omitted paths are local data and may be sensitive.
#[derive(Clone)]
pub struct LiveSnapshot {
    pub commit: GitSha,
    pub tree: GitSha,
    pub reference: String,
    pub flags: Vec<Flag>,
    pub omissions: BTreeMap<PathBuf, Omission>,
    /// The committed-repository walk can skip Git-ignored untracked paths
    /// without listing them in `omissions`. The private walk records them.
    pub may_skip_ignored: bool,
    pub bytes_streamed: u64,
    repo: PathBuf,
}

impl std::fmt::Debug for LiveSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSnapshot")
            .field("commit", &self.commit)
            .field("tree", &self.tree)
            .field("reference", &self.reference)
            .field("omitted", &self.omissions.len())
            .finish_non_exhaustive()
    }
}

impl LiveSnapshot {
    /// Replacing this path could replace an omission, its parent or a child.
    pub fn protects(&self, path: &Path) -> bool {
        self.omission(path).is_some()
    }

    fn omission(&self, path: &Path) -> Option<Omission> {
        use std::ops::Bound::{Included, Unbounded};

        path.ancestors()
            .find_map(|p| self.omissions.get(p).copied())
            .or_else(|| {
                self.omissions
                    .range::<Path, _>((Included(path), Unbounded))
                    .next()
                    .filter(|(p, _)| p.starts_with(path))
                    .map(|(_, reason)| *reason)
            })
    }
}

/// Pinned at construction, before creating anything. A linked worktree has
/// both a per-checkout and a common Git directory.
struct Location {
    paths: ConfigPaths,
    dirs: (PathBuf, PathBuf, PathBuf),
    identity: Vec<u8>,
    env: UserEnv,
}

fn project_dir(path: &Path) -> io::Result<Dir> {
    Dir::open_root(path).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("cannot open project folder {}: {e}", path.display()),
        )
    })
}

fn identity(root: &Dir, repo: &SourceRepo, storage: &Path, tasks: &Path) -> io::Result<Vec<u8>> {
    let stat = root.stat()?;
    let mut id = format!("{}:{}\n", stat.dev, stat.ino);
    if let Some(user) = repo.user() {
        for dir in [user.git().git_dir(), user.common_dir()] {
            // A .git file may point to metadata outside the work tree.
            for output in [storage, tasks] {
                if dir.starts_with(output) || output.starts_with(dir) {
                    return Err(io::Error::other(format!(
                        "snapshot storage or tasks at {} overlap Git metadata at {}",
                        output.display(),
                        dir.display()
                    )));
                }
            }
            let st = Dir::open_root(dir).and_then(|d| d.stat()).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot inspect Git directory {}: {e}", dir.display()),
                )
            })?;
            id.push_str(&format!("{}:{}\n", st.dev, st.ino));
        }
    }
    if let SourceRepo::Unborn(_, branch) = repo {
        id.push_str(branch);
    }
    Ok(id.into_bytes())
}

// The lock is the first write in a committed repository. Refuse links even
// before acquiring it, since a link from repos/ could point into the project.
fn check_repos(storage: &Path, user: &UserRepo) -> io::Result<()> {
    let repos = storage.join("repos");
    for path in [
        &repos,
        &repos.join(".home"),
        &repos.join(format!("{}.git", user.repo_hash())),
    ] {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(storage_error(path, e)),
            Ok(st) if st.is_dir() => {}
            Ok(_) => return Err(storage_error(path, "unsafe harness directory")),
        }
    }
    Ok(())
}

fn storage_error(path: &Path, e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("snapshot storage at {}: {e}", path.display()))
}

// Free space can disappear between the probe and writing the spool or pack.
// Keep capture limits, cancellation and errors reading the project distinct.
fn publication_error(path: &Path, error: CaptureError) -> CaptureError {
    match error {
        CaptureError::FastImport(e) => CaptureError::FastImport(storage_error(path, e).to_string()),
        CaptureError::Git(e) => storage_error(path, e).into(),
        CaptureError::Io(e)
            if matches!(
                e.kind(),
                io::ErrorKind::StorageFull
                    | io::ErrorKind::QuotaExceeded
                    | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            io::Error::new(e.kind(), storage_error(path, e)).into()
        }
        other => other,
    }
}

// Directory names can contain credentials. Redact at the public boundary so
// errors from path resolution and Git receive the same treatment as our own.
fn redacted(scanner: &Scanner, error: CaptureError) -> CaptureError {
    match error {
        CaptureError::Io(e) => {
            let message = scanner.redact(&e.to_string());
            if message.hits.is_empty() {
                e.into()
            } else {
                io::Error::new(e.kind(), message.text).into()
            }
        }
        CaptureError::Git(e) => {
            let message = scanner.redact(&e.to_string());
            if message.hits.is_empty() {
                e.into()
            } else {
                GitError::Refused(message.text).into()
            }
        }
        CaptureError::FastImport(message) => {
            CaptureError::FastImport(scanner.redact(&message).text)
        }
        CaptureError::TotalCap { path, cap }
            if !scanner.scan(&path.to_string_lossy()).is_empty() =>
        {
            CaptureError::TotalCap {
                path: "[sensitive path]".into(),
                cap,
            }
        }
        other => other,
    }
}

impl Location {
    fn check_dirs(&self) -> io::Result<()> {
        let dirs = self.paths.snapshot_dirs()?;
        for (what, expected, current) in [
            ("project folder", &self.dirs.0, &dirs.0),
            ("snapshot storage", &self.dirs.1, &dirs.1),
            ("tasks directory", &self.dirs.2, &dirs.2),
        ] {
            if expected != current {
                return Err(io::Error::other(format!(
                    "{what} {} changed during the session",
                    expected.display()
                )));
            }
        }
        Ok(())
    }

    fn check(&self) -> Result<(Dir, SourceRepo), GitError> {
        self.check_dirs()?;
        let root = project_dir(&self.dirs.0)?;
        let repo = classify(&self.dirs.0, self.env.clone())?;
        if identity(&root, &repo, &self.dirs.1, &self.dirs.2)? != self.identity {
            return Err(GitError::Refused(format!(
                "the folder, Git directory or unborn branch changed during the session at {}",
                self.dirs.0.display()
            )));
        }
        Ok((root, repo))
    }

    // The task root may not exist, especially for a critic-only request. Check
    // its filesystem without creating a task directory.
    fn space(&self, probe: &mut dyn FnMut(&Path) -> io::Result<u64>) -> io::Result<()> {
        for (what, path) in [
            ("snapshot storage", &self.dirs.1),
            ("tasks directory", &self.dirs.2),
        ] {
            let failed = |e: io::Error| {
                io::Error::new(
                    e.kind(),
                    format!("cannot check free space for {what} {}: {e}", path.display()),
                )
            };
            let mut dir = path.as_path();
            while !dir.try_exists().map_err(failed)? {
                dir = dir
                    .parent()
                    .ok_or_else(|| io::Error::other("missing volume"))?;
            }
            if probe(dir).map_err(failed)? < Caps::default().total_streamed {
                return Err(io::Error::other(format!(
                    "not enough free space for {what} {} (need 1 GiB)",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

/// A synchronous snapshot source for one trusted project and session. Use it
/// on a blocking thread. Creating a source validates the root but creates no
/// storage. Reuse the source so exclusions only grow throughout the session.
pub struct SnapshotSource {
    location: Location,
    session: String,
    ignore: SessionIgnore,
    scanner: Scanner,
    history: private::History,
    repo: Option<Arc<HarnessRepo>>,
}

impl SnapshotSource {
    pub fn new(
        paths: &ConfigPaths,
        trust: TrustState,
        session: &str,
        scanner: &Scanner,
    ) -> Result<Self, CaptureError> {
        Self::open(paths, trust, session, scanner, UserEnv::from_process())
            .map_err(|e| redacted(scanner, e))
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn new_with_env(
        paths: &ConfigPaths,
        trust: TrustState,
        session: &str,
        scanner: &Scanner,
        env: UserEnv,
    ) -> Result<Self, CaptureError> {
        Self::open(paths, trust, session, scanner, env).map_err(|e| redacted(scanner, e))
    }

    fn open(
        paths: &ConfigPaths,
        trust: TrustState,
        session: &str,
        scanner: &Scanner,
        env: UserEnv,
    ) -> Result<Self, CaptureError> {
        if trust != TrustState::Trusted {
            return Err(GitError::Refused("snapshots require a trusted folder".into()).into());
        }
        HarnessRepo::check_session(session)?;
        let dirs = paths.snapshot_dirs()?;
        let root = project_dir(&dirs.0)?;
        let repo = classify(&dirs.0, env.clone())?;
        let identity = identity(&root, &repo, &dirs.1, &dirs.2)?;
        let ignore = if matches!(repo, SourceRepo::Committed(_)) {
            SessionIgnore::load(&dirs.0, &dirs.1, None, Some(session)).map_err(io::Error::other)?
        } else {
            SessionIgnore::from_sources(
                &dirs.0,
                &dirs.1,
                None,
                Some(session),
                false,
                private::exclusions(&root, &dirs.1, scanner)?,
            )
        };
        Ok(Self {
            location: Location {
                paths: paths.clone(),
                dirs,
                identity,
                env,
            },
            session: session.to_owned(),
            ignore,
            scanner: scanner.clone(),
            history: private::History::default(),
            repo: None,
        })
    }

    /// Read the pinned objects, or release a reference with [HarnessRepo::unpin]
    /// after its last use.
    pub fn repo(&self) -> Option<&HarnessRepo> {
        self.repo.as_deref()
    }

    /// Keep reading or releasing a pinned snapshot after giving the source
    /// back to the session for its next walk.
    pub fn shared_repo(&self) -> Option<Arc<HarnessRepo>> {
        self.repo.clone()
    }

    /// Whether any remembered exclusion covers this project-relative path,
    /// including when neither snapshot of the current request succeeded.
    pub fn excluded(&self, path: &Path) -> bool {
        self.history.excluded(path) || self.ignore.matches_as_written(path, false)
    }

    /// Override the private walk's clock and optionally the (mtime, ctime)
    /// seconds supplied to its cache. Actual file reads use real stat checks.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_cache_clock_for_tests(
        &mut self,
        start: i64,
        coarse: bool,
        file_times: Option<(i64, i64)>,
    ) {
        self.history.test_clock = Some(private::TestClock {
            start,
            coarse,
            file_times,
        });
    }

    /// Take a new snapshot without advancing any integration branch. Return
    /// false from the callback to cancel. Counts advance while listing and
    /// reading, then stay at their final values during validation and import.
    /// The callback runs once more just before publication. With Git history
    /// it also runs while waiting for the landing lock.
    pub fn take(
        &mut self,
        caps: Caps,
        progress: impl FnMut(Progress) -> bool,
    ) -> Result<LiveSnapshot, CaptureError> {
        self.capture(caps, progress, crate::harness::free_bytes)
            .map_err(|e| redacted(&self.scanner, e))
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn take_with_space(
        &mut self,
        caps: Caps,
        progress: impl FnMut(Progress) -> bool,
        space: impl FnMut(&Path) -> io::Result<u64>,
    ) -> Result<LiveSnapshot, CaptureError> {
        self.capture(caps, progress, space)
            .map_err(|e| redacted(&self.scanner, e))
    }

    fn capture(
        &mut self,
        caps: Caps,
        mut progress: impl FnMut(Progress) -> bool,
        mut space: impl FnMut(&Path) -> io::Result<u64>,
    ) -> Result<LiveSnapshot, CaptureError> {
        let loc = &self.location;
        let limits = Caps::default();
        let caps = Caps {
            per_file: caps.per_file.min(limits.per_file),
            total_streamed: caps.total_streamed.min(limits.total_streamed),
            entries: caps.entries.min(limits.entries),
        };
        Progress::default().report(&mut progress)?;
        let (root, source) = loc.check()?;
        let (project, storage, _) = &loc.dirs;
        let reference = format!(
            "refs/fusor/live/{}/{:032x}",
            self.session,
            fastrand::u128(..)
        );
        let mut omissions = BTreeMap::new();
        let (repo, captured) = if let SourceRepo::Committed(user) = &source {
            check_repos(storage, user)?;
            let lock = LandingLock::blocking(storage, user, || progress(Progress::default()))
                .map_err(|e| match e.raw_os_error() {
                    Some(_) => storage_error(storage, e),
                    None => e,
                })?;
            check_repos(storage, user)?;
            let h = HarnessRepo::open_or_create(storage, user)?;
            let c = super::take_capture(
                &h,
                user,
                &lock,
                &reference,
                caps,
                &self.ignore,
                &mut progress,
            )?;
            (h, c)
        } else {
            let exclusions = private::exclusions(&root, storage, &self.scanner)?;
            self.ignore.remember(exclusions.clone());
            let (rules, attrs) = source.rules(project, &loc.env)?;
            loc.space(&mut space)?;
            HarnessRepo::prepare_storage(storage).map_err(|e| storage_error(storage, e))?;
            loc.check_dirs()?;
            let (h, base) = HarnessRepo::private(storage, project, &self.session, &loc.identity)
                .map_err(|e| storage_error(storage, e))?;
            let mut walk = private::Request {
                repo: &h,
                root: project,
                base: &base,
                reference: &reference,
                ignore: &self.ignore,
                scanner: &self.scanner,
                progress: &mut progress,
                omissions: &mut omissions,
                caps,
            };
            let validate = || -> Result<(), CaptureError> {
                let (_, current) = loc.check()?;
                if exclusions != private::exclusions(&root, storage, &self.scanner)?
                    || current.rules(project, &loc.env)? != (rules.clone(), attrs.clone())
                {
                    return Err(io::Error::other("exclusions changed during snapshot").into());
                }
                loc.space(&mut space)?;
                h.check_private_storage()
                    .map_err(|e| storage_error(storage, e))?;
                Ok(())
            };
            let c = self
                .history
                .capture(&mut walk, &root, &rules, &attrs, validate)
                .map_err(|e| publication_error(storage, e))?;
            (h, c)
        };
        omissions.extend(captured.flags.iter().filter_map(flag_omission));
        let snapshot = LiveSnapshot {
            commit: captured.commit,
            tree: captured.tree,
            flags: captured.flags,
            reference,
            omissions,
            may_skip_ignored: matches!(source, SourceRepo::Committed(_)),
            bytes_streamed: captured.bytes_streamed,
            repo: repo.path().to_owned(),
        };
        self.repo = Some(Arc::new(repo));
        Ok(snapshot)
    }

    /// Compare immutable trees, even if the branch has moved. Inspect
    /// [SnapshotChanges::withheld] before inferring an addition or deletion.
    /// Callers still need to redact any blob content they send for review.
    pub fn changes(
        &self,
        before: &LiveSnapshot,
        after: &LiveSnapshot,
    ) -> Result<SnapshotChanges, GitError> {
        self.changes_with_progress(before, after, |_| true)
    }

    /// Like [Self::changes], with a callback that can return false to cancel.
    /// Entries count omissions from both snapshots and Git diff records
    /// processed, including paths that occur more than once. Byte counts stay zero.
    pub fn changes_with_progress(
        &self,
        before: &LiveSnapshot,
        after: &LiveSnapshot,
        mut progress: impl FnMut(Progress) -> bool,
    ) -> Result<SnapshotChanges, GitError> {
        let h = self
            .repo()
            .filter(|h| h.path() == before.repo && h.path() == after.repo)
            .ok_or_else(|| GitError::Refused("snapshots belong to different histories".into()))?;
        let mut counts = Progress::default();
        counts.report(&mut progress)?;
        let mut withheld = BTreeMap::new();
        for path in before.omissions.keys().chain(after.omissions.keys()) {
            withheld.entry(path.clone()).or_insert_with(|| Withheld {
                before: before.omission(path),
                after: after.omission(path),
            });
            counts.entries += 1;
            if counts.entries.is_multiple_of(256) {
                counts.report(&mut progress)?;
            }
        }
        // Git also reports paths below an omitted directory as deleted. A
        // committed capture can store a link or gitlink directly in the tree.
        let by_mode = |entry: &Option<(u32, String)>| match entry {
            Some((0o120000, _)) => Some(Omission::Link),
            Some((0o160000, _)) => Some(Omission::NestedRepository),
            _ => None,
        };
        let mut changes = Vec::new();
        counts.report(&mut progress)?;
        crate::diff::visit_changes(h, &before.tree, &after.tree, |c| {
            counts.entries += 1;
            if counts.entries.is_multiple_of(256) {
                counts.report(&mut progress)?;
            }
            let mut reason = Withheld {
                before: before.omission(&c.path).or_else(|| by_mode(&c.before)),
                after: after.omission(&c.path).or_else(|| by_mode(&c.after)),
            };
            if reason.before.is_none() && reason.after.is_none() {
                if !self.excluded(&c.path) {
                    changes.push(c);
                    return Ok(());
                }
                reason.before = Some(Omission::Ignored);
                reason.after = Some(Omission::Ignored);
            }
            withheld.insert(c.path, reason);
            Ok(())
        })?;
        counts.report(&mut progress)?;
        Ok(SnapshotChanges { changes, withheld })
    }
}
