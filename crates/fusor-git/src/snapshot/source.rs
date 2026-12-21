//! The request-level snapshot source. No supervisor, task or integration ref is needed.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, TrustState};
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, GitSha};
use fusor_secrets::Scanner;

use crate::capture::private;
use crate::fusorignore::SessionIgnore;
use crate::user_repo::{SourceRepo, classify};
use crate::walk::Dir;
use crate::{Caps, CaptureError, GitError, HarnessRepo, LandingLock, UserEnv, UserRepo};

/// A path left out of private history still occupies its name in the live folder.
/// A directory entry stands for its entire subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

/// Counts only. A path may itself contain a secret.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub entries: u64,
    pub bytes_read: u64,
    pub bytes_streamed: u64,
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
        path.ancestors().any(|p| self.omissions.contains_key(p))
            || self
                .omissions
                .range(path.to_owned()..)
                .next()
                .is_some_and(|(p, _)| p.starts_with(path))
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

fn identity(root: &Dir, repo: &SourceRepo, storage: &Path, tasks: &Path) -> io::Result<Vec<u8>> {
    let stat = root.stat()?;
    let mut id = format!("{}:{}\n", stat.dev, stat.ino);
    if let Some(user) = repo.user() {
        for dir in [user.git().git_dir(), user.common_dir()] {
            // A .git file may point to metadata outside the work tree.
            for output in [storage, tasks] {
                if dir.starts_with(output) || output.starts_with(dir) {
                    return Err(io::Error::other(
                        "snapshot storage or tasks overlap Git metadata",
                    ));
                }
            }
            let st = Dir::open_root(dir)?.stat()?;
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
            Err(e) => return Err(e),
            Ok(st) if st.is_dir() => {}
            Ok(_) => return Err(io::Error::other("unsafe harness directory")),
        }
    }
    Ok(())
}

impl Location {
    fn check(&self) -> Result<(Dir, SourceRepo), GitError> {
        if self.paths.snapshot_dirs()? != self.dirs {
            return Err(GitError::Refused("snapshot directories changed".into()));
        }
        let root = Dir::open_root(&self.dirs.0)?;
        let repo = classify(&self.dirs.0, self.env.clone())?;
        if identity(&root, &repo, &self.dirs.1, &self.dirs.2)? != self.identity {
            return Err(GitError::Refused(
                "the folder, Git directory or unborn branch changed during the session".into(),
            ));
        }
        Ok((root, repo))
    }

    // The task root may not exist, especially for a critic-only request. Check
    // its filesystem without creating a task directory.
    fn space(&self, probe: &mut dyn FnMut(&Path) -> io::Result<u64>) -> io::Result<()> {
        for path in [&self.dirs.1, &self.dirs.2] {
            let mut dir = path.as_path();
            while !dir.try_exists()? {
                dir = dir
                    .parent()
                    .ok_or_else(|| io::Error::other("missing volume"))?;
            }
            if probe(dir)? < Caps::default().total_streamed {
                return Err(io::Error::other(format!(
                    "not enough free space on {} for private history (need 1 GiB)",
                    dir.display()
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
    repo: Option<HarnessRepo>,
}

impl SnapshotSource {
    pub fn new(
        paths: &ConfigPaths,
        trust: TrustState,
        session: &str,
        scanner: &Scanner,
    ) -> Result<Self, CaptureError> {
        Self::open(paths, trust, session, scanner, UserEnv::from_process())
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn new_with_env(
        paths: &ConfigPaths,
        trust: TrustState,
        session: &str,
        scanner: &Scanner,
        env: UserEnv,
    ) -> Result<Self, CaptureError> {
        Self::open(paths, trust, session, scanner, env)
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
        let root = Dir::open_root(&dirs.0)?;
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
                private::exclusions(&root, &dirs.1)?,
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
        self.repo.as_ref()
    }

    /// Take a new snapshot without advancing any integration branch. Return
    /// false from the callback to cancel. Private walks report counts while
    /// listing and reading. Existing work-tree captures use [super::take]'s
    /// locking and capture semantics.
    pub fn take(
        &mut self,
        caps: Caps,
        progress: impl FnMut(Progress) -> bool,
    ) -> Result<LiveSnapshot, CaptureError> {
        self.capture(caps, progress, crate::harness::free_bytes)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn take_with_space(
        &mut self,
        caps: Caps,
        progress: impl FnMut(Progress) -> bool,
        space: impl FnMut(&Path) -> io::Result<u64>,
    ) -> Result<LiveSnapshot, CaptureError> {
        self.capture(caps, progress, space)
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
        if !progress(Progress::default()) {
            return Err(io::Error::other("snapshot cancelled").into());
        }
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
            let lock = LandingLock::blocking(storage, user)?;
            check_repos(storage, user)?;
            let h = HarnessRepo::open_or_create(storage, user)?;
            let c = super::take_capture(&h, user, &lock, &reference, caps, &self.ignore)?;
            (h, c)
        } else {
            let exclusions = private::exclusions(&root, storage)?;
            self.ignore.remember(exclusions.clone());
            let (rules, attrs) = source.rules(project, &loc.env)?;
            loc.space(&mut space)?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(storage)?;
            if loc.paths.snapshot_dirs()? != loc.dirs {
                return Err(
                    io::Error::other("snapshot directories changed during creation").into(),
                );
            }
            let (h, base) = HarnessRepo::private(storage, project, &self.session, &loc.identity)?;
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
            let c = self.history.capture(&mut walk, &root, &rules, &attrs, || {
                let (_, current) = loc.check()?;
                if exclusions != private::exclusions(&root, storage)?
                    || current.rules(project, &loc.env)? != (rules.clone(), attrs.clone())
                {
                    return Err(io::Error::other("exclusions changed during snapshot").into());
                }
                loc.space(&mut space)?;
                h.check_private_storage()?;
                Ok(())
            })?;
            (h, c)
        };
        let snapshot = LiveSnapshot {
            commit: captured.commit,
            tree: captured.tree,
            flags: captured.flags,
            reference,
            omissions,
            bytes_streamed: captured.bytes_streamed,
            repo: repo.path().to_owned(),
        };
        self.repo = Some(repo);
        Ok(snapshot)
    }

    /// Compare immutable trees, even if the branch has moved. A private omission
    /// on either side is unknown, never evidence of creation or deletion.
    /// Callers still need to redact any blob content they send for review.
    pub fn changes(
        &self,
        before: &LiveSnapshot,
        after: &LiveSnapshot,
    ) -> Result<Vec<FileChange>, GitError> {
        let h = self
            .repo()
            .filter(|h| h.path() == before.repo && h.path() == after.repo)
            .ok_or_else(|| GitError::Refused("snapshots belong to different histories".into()))?;
        let mut changes = crate::diff::changes(h, &before.tree, &after.tree)?;
        changes.retain(|c| {
            !before.protects(&c.path)
                && !after.protects(&c.path)
                && !self.history.excluded(&c.path)
                && !self.ignore.matches_as_written(&c.path, false)
        });
        Ok(changes)
    }
}
