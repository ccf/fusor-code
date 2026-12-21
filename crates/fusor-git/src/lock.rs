//! Every live write and sync locks the canonical root first, then the
//! common Git directory when present. This order also serializes a folder
//! session and a checkout session after the folder becomes a repository.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::capture::private::{CheckedRules, Destinations};
use crate::harness::HarnessRepo;
use crate::{GitError, UserRepo};

/// A held landing lock. Explicit unlock prevents an inherited descriptor
/// from keeping a lock alive in a child (Ruling 88).
#[derive(Debug)]
pub struct LandingLock {
    files: Vec<File>,
    user: UserRepo,
    storage: PathBuf,
    pub(crate) session: Option<crate::walk::Dir>,
}

impl LandingLock {
    /// Journalled landings and reverts keep evidence of completed deletions
    /// in their session, including when the work tree has no Git directory.
    pub fn with_session(mut self, session: &str) -> io::Result<Self> {
        self.session = Some(HarnessRepo::session_dir(&self.storage, session)?);
        Ok(self)
    }

    /// The common repository lock, or the root lock in a plain folder.
    pub fn path(fusor_dir: &Path, user: &UserRepo) -> PathBuf {
        if user.is_plain() {
            return Self::root_path(fusor_dir, user);
        }
        fusor_dir
            .join("repos")
            .join(format!("{}.land.lock", user.repo_hash()))
    }

    fn root_path(fusor_dir: &Path, user: &UserRepo) -> PathBuf {
        fusor_dir.join(format!("{}.root.lock", user.worktree_hash()))
    }

    /// The saved discovery also identifies the root during crash settlement.
    pub fn user(&self) -> &UserRepo {
        &self.user
    }

    pub(crate) fn check_write(&self, path: &Path, h: &HarnessRepo) -> Result<(), GitError> {
        self.check_writes(h, [path], true).map(drop)
    }

    pub(crate) fn check_writes<'a>(
        &self,
        h: &HarnessRepo,
        paths: impl IntoIterator<Item = &'a Path>,
        remember: bool,
    ) -> Result<CheckedRules, GitError> {
        // Observe changing inputs before reading the plan's rules, so a
        // concurrent change can invalidate the decision, even on first use.
        let mut inputs = CheckedRules::default();
        inputs.watch(self.storage.join(crate::fusorignore::USER_FILE))?;
        inputs.watch(self.user.root().join(crate::fusorignore::REPO_FILE))?;
        if self.user.is_private() {
            inputs.watch(h.omissions_path())?;
            h.refresh_omissions()?;
        }
        if !self.user.is_plain() {
            let git = self.user.git().git_dir();
            inputs.watch(self.user.root().join(".git"))?;
            for name in ["HEAD", "commondir", "config.worktree"] {
                inputs.watch(git.join(name))?;
            }
            for name in ["config", "packed-refs", "reftable/tables.list"] {
                inputs.watch(self.user.common_dir().join(name))?;
            }
            if let Some(target) = self.user.unborn_ref() {
                inputs.watch(target)?;
            } else {
                // Ignore decisions for tracked files depend on the commit,
                // which can move without changing HEAD or packed-refs.
                let mut name = String::from("HEAD");
                let mut seen = std::collections::HashSet::new();
                while let Some(target) = self.user.git().symbolic_ref(&name, false)? {
                    if !seen.insert(target.clone()) {
                        return Err(GitError::Refused("cyclic symbolic ref".into()));
                    }
                    inputs.watch(self.user.common_dir().join(&target))?;
                    if git != self.user.common_dir() {
                        inputs.watch(git.join(&target))?;
                    }
                    name = target;
                }
            }
        }
        let config = self.user.git().config_files()?;
        for path in &config {
            inputs.watch(path.clone())?;
        }
        let mut checked = self.check_rules(h, paths, remember)?;
        // An include could have changed between Git reporting the origins
        // and us taking their first stamps. Never publish a partial watch list.
        if self.user.git().config_files()? != config {
            return Err(GitError::Refused(
                "Git config sources changed during verification".into(),
            ));
        }
        checked.include_inputs(inputs);
        Ok(checked)
    }

    fn check_rules<'a>(
        &self,
        h: &HarnessRepo,
        paths: impl IntoIterator<Item = &'a Path>,
        remember: bool,
    ) -> Result<CheckedRules, GitError> {
        if self.user.is_private() {
            return self
                .user
                .source()?
                .check_paths(h, paths.into_iter().map(Path::to_owned), remember)?
                .ok_or_else(|| {
                    GitError::Refused("a destination overlaps an excluded path".into())
                });
        }
        let user = &self.user;
        user.check_identity()?;
        let ignore =
            crate::fusorignore::SessionIgnore::load(user.root(), &self.storage, None, None)
                .map_err(io::Error::other)?;
        let scanner = fusor_secrets::Scanner::empty();
        let refused = |_| {
            GitError::Refused("a destination is excluded or its rules cannot be verified".into())
        };
        let mut live = Destinations::new(
            h,
            user.root(),
            &user.ignore_sources()?,
            &user.attribute_files()?,
            &scanner,
            Some(user),
        )
        .map_err(refused)?;
        for path in paths {
            if ignore.matches(path, false) {
                return Err(GitError::Refused(
                    "a destination is excluded by .fusorignore".into(),
                ));
            }
            if live.excludes(path).map_err(refused)? {
                return Err(GitError::Refused("a destination is excluded".into()));
            }
        }
        live.checked().map_err(refused)
    }

    fn new(fusor_dir: &Path, user: &UserRepo) -> io::Result<Self> {
        if user.is_private() {
            user.source()
                .map_err(io::Error::other)?
                .prepare_storage(fusor_dir)?;
        } else {
            crate::harness::create_repos_dir(fusor_dir)?;
        }
        Ok(Self {
            files: Vec::new(),
            user: user.clone(),
            storage: fusor_dir.canonicalize()?,
            session: None,
        })
    }

    fn paths(&self) -> impl Iterator<Item = PathBuf> + use<> {
        std::iter::once(Self::root_path(&self.storage, &self.user))
            .chain((!self.user.is_plain()).then(|| Self::path(&self.storage, &self.user)))
    }

    /// Try each lock synchronously. On contention, notify the caller once
    /// and wait off the async runtime.
    pub async fn acquire(
        fusor_dir: &Path,
        user: &UserRepo,
        on_wait: impl FnOnce(),
    ) -> io::Result<LandingLock> {
        let mut lock = Self::new(fusor_dir, user)?;
        let mut notify = Some(on_wait);
        for path in lock.paths() {
            let file = open(&path)?;
            match file.try_lock() {
                Ok(()) => lock.files.push(file),
                Err(TryLockError::Error(e)) => return Err(e),
                Err(TryLockError::WouldBlock) => {
                    if let Some(call) = notify.take() {
                        call();
                    }
                    let file = tokio::task::spawn_blocking(move || file.lock().map(|()| file))
                        .await
                        .map_err(io::Error::other)??;
                    lock.files.push(file);
                }
            }
        }
        Ok(lock)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn for_tests(fusor_dir: &Path, user: &UserRepo) -> io::Result<LandingLock> {
        Self::blocking(fusor_dir, user, || true)
    }

    /// Synchronous snapshots must still honour cancellation while another
    /// session holds either lock.
    pub(crate) fn blocking(
        fusor_dir: &Path,
        user: &UserRepo,
        mut keep_waiting: impl FnMut() -> bool,
    ) -> io::Result<LandingLock> {
        let mut lock = Self::new(fusor_dir, user)?;
        for path in lock.paths() {
            let file = open(&path)?;
            loop {
                match file.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::Error(e)) => return Err(e),
                    Err(TryLockError::WouldBlock) => {
                        if !keep_waiting() {
                            return Err(io::Error::other("snapshot cancelled"));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                }
            }
            lock.files.push(file);
        }
        Ok(lock)
    }

    pub(crate) fn check(&self, h: &HarnessRepo, user: Option<&UserRepo>) -> io::Result<()> {
        let expected = if self.user.is_private() {
            self.user.source().map_err(io::Error::other)?.private_path()
        } else {
            self.storage
                .join("repos")
                .join(format!("{}.git", self.user.repo_hash()))
        };
        if expected == h.path()
            && user.is_none_or(|u| {
                u.root() == self.user.root() && u.repo_hash() == self.user.repo_hash()
            })
        {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the landing lock held is for {}, not {}",
                expected.display(),
                h.path().display()
            ),
        ))
    }
}

fn open(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        if !parent.try_exists()? {
            use std::os::unix::fs::DirBuilderExt;
            match std::fs::DirBuilder::new().mode(0o700).create(parent) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        if !parent.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("unsafe landing lock directory"));
        }
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

impl Drop for LandingLock {
    fn drop(&mut self) {
        for file in self.files.iter().rev() {
            let _ = file.unlock();
        }
    }
}
