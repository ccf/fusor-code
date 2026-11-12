//! The harness repo: one bare repo per user repo at `<fusor_dir>/repos/<hash>.git`, a byte copy
//! of the user's objects that Fusor owns (Spike 17, Decision 1; Rulings 47 and 91).

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use fusor_protocol::task::GitSha;

use crate::lock::LandingLock;
use crate::runner::{self, GitError, HarnessGit};
use crate::user_repo::UserRepo;

/// Headroom kept free on `fusor_dir`'s filesystem on top of the user's object size (Ruling 91).
const CLONE_HEADROOM: u64 = 1 << 30;

/// A repository's object format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectFormat::Sha1 => "sha1",
            ObjectFormat::Sha256 => "sha256",
        }
    }
}

/// One entry of `ls-tree -r`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// The git mode, such as `0o100644`, `0o100755`, `0o120000` or `0o160000`.
    pub mode: u32,
    /// `blob` or `commit` (a gitlink).
    pub kind: String,
    pub sha: GitSha,
    /// Relative to the tree's root.
    pub path: PathBuf,
}

/// The harness repo. All git on it runs through its [`HarnessGit`].
#[derive(Debug)]
pub struct HarnessRepo {
    path: PathBuf,
    git: HarnessGit,
    object_format: ObjectFormat,
    shallow: bool,
}

/// Creates `<fusor_dir>/repos` (mode 0700) if missing.
pub(crate) fn create_repos_dir(fusor_dir: &Path) -> io::Result<PathBuf> {
    let repos = fusor_dir.join("repos");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&repos)?;
    Ok(repos)
}

impl HarnessRepo {
    /// Opens the harness repo for `user`, creating it if needed. It first refuses a git older
    /// than [`MIN_GIT_VERSION`](crate::MIN_GIT_VERSION), checked once per process. Creation
    /// checks free space on `fusor_dir`'s filesystem against the user's object size plus 1 GiB,
    /// removes temp clones left by dead processes, clones into a temp directory under `repos/`,
    /// sets `gc.auto 0` and `maintenance.auto false` there and renames it into place; a rename
    /// that loses a race opens the winner.
    pub fn open_or_create(fusor_dir: &Path, user: &UserRepo) -> Result<HarnessRepo, GitError> {
        Self::create_with(fusor_dir, user, free_bytes)
    }

    /// [`HarnessRepo::open_or_create`] with the free-space probe supplied, for tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn open_or_create_with_probe(
        fusor_dir: &Path,
        user: &UserRepo,
        free_bytes: fn(&Path) -> io::Result<u64>,
    ) -> Result<HarnessRepo, GitError> {
        Self::create_with(fusor_dir, user, free_bytes)
    }

    fn create_with(
        fusor_dir: &Path,
        user: &UserRepo,
        free_bytes: fn(&Path) -> io::Result<u64>,
    ) -> Result<HarnessRepo, GitError> {
        runner::require_git_version()?;
        let repos = create_repos_dir(fusor_dir)?.canonicalize()?;
        let fusor_dir = repos.parent().unwrap_or(&repos).to_path_buf();
        refuse_a_borrower(&repos, user)?;
        let hash = user.repo_hash();
        let path = repos.join(format!("{hash}.git"));
        if path.exists() {
            return Self::open(&fusor_dir, &path);
        }
        remove_stale_temps(&repos)?;

        let need = user.git().object_bytes()? + CLONE_HEADROOM;
        let free = free_bytes(&fusor_dir)?;
        if free < need {
            return Err(GitError::Refused(format!(
                "not enough free space for the harness repo in {}: needs {need} bytes free \
                 (the repo's objects plus 1 GiB), {free} available",
                repos.display()
            )));
        }

        let tmp = repos.join(format!(
            ".tmp-{hash}-{}-{:016x}",
            std::process::id(),
            fastrand::u64(..)
        ));
        let made = clone_into(&fusor_dir, user, &tmp).and_then(|()| {
            let git = HarnessGit::new(&fusor_dir, &tmp)?;
            git.run_str(&["config", "gc.auto", "0"])?;
            git.run_str(&["config", "maintenance.auto", "false"])?;
            Ok(())
        });
        if let Err(e) = made {
            let _ = fs::remove_dir_all(&tmp);
            return Err(e);
        }
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_dir_all(&tmp);
            // Another process renamed its copy into place first: open the winner.
            if !path.exists() {
                return Err(e.into());
            }
        }
        Self::open(&fusor_dir, &path)
    }

    fn open(fusor_dir: &Path, path: &Path) -> Result<HarnessRepo, GitError> {
        let git = HarnessGit::new(fusor_dir, path)?;
        let format = git.run_str(&["rev-parse", "--show-object-format"])?;
        let object_format = match format.as_str() {
            "sha1" => ObjectFormat::Sha1,
            "sha256" => ObjectFormat::Sha256,
            other => {
                return Err(GitError::Output {
                    argv: vec!["rev-parse".into(), "--show-object-format".into()],
                    detail: other.to_owned(),
                });
            }
        };
        let shallow = git.run_str(&["rev-parse", "--is-shallow-repository"])? == "true";
        Ok(HarnessRepo {
            path: git.git_dir().to_path_buf(),
            git,
            object_format,
            shallow,
        })
    }

    /// The harness repo's canonical path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn git(&self) -> &HarnessGit {
        &self.git
    }

    pub fn is_shallow(&self) -> bool {
        self.shallow
    }

    /// The object format, which every borrower must share to read its alternates.
    pub fn hash_object_format(&self) -> ObjectFormat {
        self.object_format
    }

    /// Fetches the user's branches to `refs/fusor/user/heads/*`, pruning deleted ones, and
    /// this work tree's `HEAD` to `refs/fusor/user/head/<worktree-hash>` (Ruling 91). Feeding needs the landing lock
    /// (Ruling 33). The fetch reads the user's git dir and never touches its index.
    pub fn feed(&self, user: &UserRepo, _lock: &LandingLock) -> Result<(), GitError> {
        let head = format!("+HEAD:refs/fusor/user/head/{}", user.worktree_hash());
        // `--prune` drops branches the user deleted, so `feature` becoming `feature/x` cannot
        // block every later feed. It prunes only the destinations of these refspecs, so pins,
        // integration refs and other work trees' `HEAD`s are never touched.
        let args: [&OsStr; 9] = [
            OsStr::new("fetch"),
            OsStr::new("--prune"),
            OsStr::new("--no-auto-maintenance"),
            OsStr::new("--no-tags"),
            OsStr::new("--no-write-fetch-head"),
            OsStr::new("--no-recurse-submodules"),
            user.git().git_dir().as_os_str(),
            OsStr::new("+refs/heads/*:refs/fusor/user/heads/*"),
            OsStr::new(&head),
        ];
        self.git.run(&args, None)?;
        Ok(())
    }

    /// Creates the harness ref `name` (under `refs/fusor/`) at `sha`, so the objects a
    /// borrower relies on stay reachable. A pin is created only if absent: a name already in
    /// use is an error, so a reused name fails loudly rather than moving another borrower's base.
    pub fn pin(&self, name: &str, sha: &GitSha) -> Result<(), GitError> {
        check_pin_name(name)?;
        let absent = "0".repeat(sha.as_str().len());
        self.git
            .run_str(&["update-ref", name, sha.as_str(), &absent])?;
        Ok(())
    }

    /// Deletes the harness ref `name`.
    pub fn unpin(&self, name: &str) -> Result<(), GitError> {
        check_pin_name(name)?;
        self.git.run_str(&["update-ref", "-d", name])?;
        Ok(())
    }

    /// The content of the blob `sha`.
    pub fn read_blob(&self, sha: &GitSha) -> Result<Vec<u8>, GitError> {
        let args = [
            OsStr::new("cat-file"),
            OsStr::new("blob"),
            OsStr::new(sha.as_str()),
        ];
        Ok(self.git.run(&args, None)?.stdout)
    }

    /// Every non-tree entry of `tree` (a tree or commit), recursively (`ls-tree -r -z
    /// --full-tree`).
    pub fn ls_tree(&self, tree: &GitSha) -> Result<Vec<TreeEntry>, GitError> {
        let args = ["ls-tree", "-r", "-z", "--full-tree", tree.as_str()].map(OsStr::new);
        let out = self.git.run(&args, None)?;
        let bad = |detail: &[u8]| GitError::Output {
            argv: args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
            detail: String::from_utf8_lossy(detail).into_owned(),
        };
        let mut entries = Vec::new();
        for record in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let tab = record
                .iter()
                .position(|b| *b == b'\t')
                .ok_or_else(|| bad(record))?;
            let (meta, path) = (&record[..tab], &record[tab + 1..]);
            let meta = std::str::from_utf8(meta).map_err(|_| bad(record))?;
            let mut parts = meta.split(' ');
            let (Some(mode), Some(kind), Some(sha), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(bad(record));
            };
            entries.push(TreeEntry {
                mode: u32::from_str_radix(mode, 8).map_err(|_| bad(record))?,
                kind: kind.to_owned(),
                sha: GitSha::parse(sha).map_err(|_| bad(record))?,
                path: PathBuf::from(OsStr::from_bytes(path)),
            });
        }
        Ok(entries)
    }
}

/// Refuses a "user repo" that borrows objects from a harness repo: a task or gate checkout.
/// Its `.git` is the agent's to rewrite (rule 3), so it is never cloned or fed from.
fn refuse_a_borrower(repos: &Path, user: &UserRepo) -> Result<(), GitError> {
    let alternates = user.common_dir().join("objects/info/alternates");
    let Ok(text) = fs::read_to_string(&alternates) else {
        return Ok(());
    };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // git reads a relative line against the repo's `objects` directory.
        let line = user.common_dir().join("objects").join(line);
        let target = line.canonicalize().unwrap_or(line);
        if target.starts_with(repos) {
            return Err(GitError::Refused(format!(
                "{} borrows objects from a harness repo; it is a Fusor checkout, not a user repo",
                user.root().display()
            )));
        }
    }
    Ok(())
}

fn check_pin_name(name: &str) -> Result<(), GitError> {
    if name.starts_with("refs/fusor/") {
        Ok(())
    } else {
        Err(GitError::Refused(format!(
            "{name} is not a harness ref under refs/fusor/"
        )))
    }
}

/// `git clone --bare --local --no-hardlinks <user common dir> <tmp>`, isolated like
/// [`HarnessGit`]: a byte copy of the user's objects that shares no inode with them and copies
/// neither the user's hooks nor their config.
fn clone_into(fusor_dir: &Path, user: &UserRepo, tmp: &Path) -> Result<(), GitError> {
    let repos = tmp.parent().unwrap_or(tmp);
    let mut cmd = runner::base_command(repos);
    runner::isolate(&mut cmd, &runner::empty_home(fusor_dir)?);
    cmd.args(["clone", "--bare", "--local", "--no-hardlinks", "--quiet"])
        .arg(user.common_dir())
        .arg(tmp);
    runner::run_checked(cmd, None)?;
    Ok(())
}

/// Removes `repos/.tmp-<hash>-<pid>-<random>` directories whose pid is no longer running.
fn remove_stale_temps(repos: &Path) -> io::Result<()> {
    for entry in fs::read_dir(repos)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(".tmp-")) else {
            continue;
        };
        let mut parts = rest.splitn(3, '-');
        let (Some(_hash), Some(pid), Some(_random)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(pid) = pid.parse::<libc::pid_t>() else {
            continue;
        };
        if pid > 0 && !process_running(pid) {
            match fs::remove_dir_all(entry.path()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

fn process_running(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 sends nothing; it only checks that the pid exists.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Bytes available to an unprivileged user on `path`'s filesystem.
fn free_bytes(path: &Path) -> io::Result<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    // SAFETY: `statvfs` is plain old data, so all zeroes is a valid value to be overwritten.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is NUL-terminated and `st` is a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::useless_conversion)]
    Ok(u64::from(st.f_bavail) * u64::from(st.f_frsize))
}
