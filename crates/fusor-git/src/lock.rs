//! The landing lock (Ruling 32): an `flock` on `<fusor_dir>/repos/<hash>.land.lock`, held during
//! every feed, snapshot sync, landing and revert. Holding one is how a caller proves it may feed
//! the harness repo (Ruling 33). [`LandingLock::acquire`] takes it off the async runtime.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::UserRepo;
use crate::harness::HarnessRepo;

/// A held landing lock. Dropping it releases the lock with an explicit `flock(LOCK_UN)`, so a
/// descriptor inherited by a forked child does not keep it held (Ruling 88).
#[derive(Debug)]
pub struct LandingLock {
    file: File,
    /// The repo hash the lock belongs to, so a holder cannot pass one repo's lock as the
    /// witness for another's landing.
    repo_hash: String,
}

impl LandingLock {
    /// `<fusor_dir>/repos/<hash>.land.lock` for `user`'s repo.
    pub fn path(fusor_dir: &Path, user: &UserRepo) -> PathBuf {
        fusor_dir
            .join("repos")
            .join(format!("{}.land.lock", user.repo_hash()))
    }

    /// Takes the lock without blocking the async runtime. It tries `LOCK_NB` first; if another
    /// holder has the lock, it calls `on_wait` (so the caller can say it is waiting for another
    /// session's landing) and then takes the blocking `flock` on a `spawn_blocking` thread.
    ///
    /// If the returned future is dropped while waiting, the blocking thread still gets the
    /// lock and releases it straight away, since nothing else holds that descriptor.
    pub async fn acquire(
        fusor_dir: &Path,
        user: &UserRepo,
        on_wait: impl FnOnce(),
    ) -> io::Result<LandingLock> {
        let file = open(fusor_dir, user)?;
        match file.try_lock() {
            Ok(()) => {
                return Ok(LandingLock {
                    file,
                    repo_hash: user.repo_hash(),
                });
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(e),
        }
        on_wait();
        let file = tokio::task::spawn_blocking(move || file.lock().map(|()| file))
            .await
            .map_err(io::Error::other)??;
        Ok(LandingLock {
            file,
            repo_hash: user.repo_hash(),
        })
    }

    /// Takes the lock, blocking, for tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn for_tests(fusor_dir: &Path, user: &UserRepo) -> io::Result<LandingLock> {
        Self::blocking(fusor_dir, user, || true)
    }

    /// Synchronous snapshots run off the async runtime, but must still honour
    /// cancellation while another session holds the landing lock.
    pub(crate) fn blocking(
        fusor_dir: &Path,
        user: &UserRepo,
        mut keep_waiting: impl FnMut() -> bool,
    ) -> io::Result<LandingLock> {
        let file = open(fusor_dir, user)?;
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
        Ok(LandingLock {
            file,
            repo_hash: user.repo_hash(),
        })
    }
}

impl LandingLock {
    /// Checks that this is the lock of `h`'s repo (`repos/<hash>.git`) and, when given, of
    /// `user`'s: the witness a landing, settle or snapshot takes.
    pub(crate) fn check(&self, h: &HarnessRepo, user: Option<&UserRepo>) -> io::Result<()> {
        let harness = format!("{}.git", self.repo_hash);
        let matches = h.path().file_name() == Some(std::ffi::OsStr::new(&harness))
            && user.is_none_or(|u| u.repo_hash() == self.repo_hash);
        if matches {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the landing lock held is for repo {}, not {}",
                    self.repo_hash,
                    h.path().display()
                ),
            ))
        }
    }
}

/// Opens the lock file (mode 0600, created if missing, never through a link) under `repos/`
/// (made mode 0700 if missing).
fn open(fusor_dir: &Path, user: &UserRepo) -> io::Result<File> {
    crate::harness::create_repos_dir(fusor_dir)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(LandingLock::path(fusor_dir, user))
}

impl Drop for LandingLock {
    fn drop(&mut self) {
        // The flock belongs to the open file description, which any duplicate of the
        // descriptor shares; closing ours alone would not release it.
        let _ = self.file.unlock();
    }
}
