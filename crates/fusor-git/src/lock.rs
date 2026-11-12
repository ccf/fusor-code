//! The landing lock (Ruling 32): an `flock` on `<fusor_dir>/repos/<hash>.land.lock`, held during
//! every feed, snapshot sync, landing and revert. Holding one is how a caller proves it may feed
//! the harness repo (Ruling 33). Task 5 adds its acquisition off the async runtime.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::UserRepo;

/// A held landing lock. Dropping it releases the lock with an explicit `flock(LOCK_UN)`, so a
/// descriptor inherited by a forked child does not keep it held (Ruling 88).
#[derive(Debug)]
pub struct LandingLock {
    file: File,
}

impl LandingLock {
    /// `<fusor_dir>/repos/<hash>.land.lock` for `user`'s repo.
    pub fn path(fusor_dir: &Path, user: &UserRepo) -> PathBuf {
        fusor_dir
            .join("repos")
            .join(format!("{}.land.lock", user.repo_hash()))
    }

    /// Takes the lock, blocking, for tests: opens the lock file (mode 0600, created if
    /// missing) under `repos/` (made mode 0700 if missing).
    #[cfg(any(test, feature = "test-util"))]
    pub fn for_tests(fusor_dir: &Path, user: &UserRepo) -> std::io::Result<LandingLock> {
        use std::fs::OpenOptions;
        use std::os::unix::fs::OpenOptionsExt;

        crate::harness::create_repos_dir(fusor_dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(Self::path(fusor_dir, user))?;
        file.lock()?;
        Ok(LandingLock { file })
    }
}

impl Drop for LandingLock {
    fn drop(&mut self) {
        // The flock belongs to the open file description, which any duplicate of the
        // descriptor shares; closing ours alone would not release it.
        let _ = self.file.unlock();
    }
}
