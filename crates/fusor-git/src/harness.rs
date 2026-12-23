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
use crate::user_repo::{CONVERSION_ATTRS, ConversionChecker, UserRepo, converts};

mod private;
pub(crate) use private::Scratch;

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

/// The most bytes of one attribute file copied at feed.
const ATTRIBUTES_CAP: u64 = 1 << 20;

/// The author and committer of every commit the harness writes.
pub const HARNESS_IDENT: (&str, &str) = ("Fusor", "fusor@localhost");
const FILTERED_MESSAGE: &str = "fusor: filtered checkout\n";

/// A change between two trees, from `diff-tree --raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeChange {
    pub old_mode: u32,
    pub new_mode: u32,
    pub old_sha: GitSha,
    pub new_sha: GitSha,
    /// `A`, `D`, `M` or `T`.
    pub status: char,
    pub path: PathBuf,
}

/// The result of [`HarnessRepo::merge_tree`]: the merged tree, whether git called the merge
/// clean (its exit status), and the paths that conflicted: the conflicted files, then the paths
/// git's conflict messages name. A merge that is not clean may name no path at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeTree {
    pub tree: GitSha,
    pub clean: bool,
    pub conflicts: Vec<PathBuf>,
}

/// The harness repo. All git on it runs through its [`HarnessGit`], and other crates reach it
/// only through the typed operations below, which build their own argv.
#[derive(Debug)]
pub struct HarnessRepo {
    path: PathBuf,
    git: HarnessGit,
    object_format: ObjectFormat,
    shallow: bool,
    omissions: std::sync::Mutex<Option<private::Omissions>>,
    /// Makes [`HarnessRepo::is_ancestor`] fail as a git error would, for tests.
    #[cfg(feature = "test-util")]
    fail_is_ancestor: std::sync::atomic::AtomicBool,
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
        if user.is_private() {
            return user.source()?.open_history(fusor_dir);
        }
        let repos = create_repos_dir(fusor_dir)?.canonicalize()?;
        let fusor_dir = repos.parent().unwrap_or(&repos).to_path_buf();
        refuse_a_borrower(&repos, user)?;
        let hash = user.repo_hash();
        let path = repos.join(format!("{hash}.git"));
        if path.exists() {
            return Self::open(&fusor_dir, &path);
        }
        remove_stale_temps(&repos)?;

        // `--dissociate` copies in every object the user repo borrows, and its repack writes
        // them into a new pack before the old ones go, so borrowed bytes count twice.
        let own = user.git().object_bytes()?;
        let borrowed = borrowed_object_bytes(&user.common_dir().join("objects"));
        let need = own + 2 * borrowed + CLONE_HEADROOM;
        let free = free_bytes(&fusor_dir)?;
        if free < need {
            return Err(GitError::Refused(format!(
                "not enough free space for the harness repo in {}: needs {need} bytes free \
                 (the repo's objects, {own}, plus {borrowed} borrowed through alternates, \
                 counted twice for the repack, plus 1 GiB), {free} available",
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
            require_self_contained(&git)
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
        Self::from_git(git)
    }

    fn from_git(git: HarnessGit) -> Result<HarnessRepo, GitError> {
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
            omissions: Default::default(),
            #[cfg(feature = "test-util")]
            fail_is_ancestor: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Makes every later [`HarnessRepo::is_ancestor`] fail as a git error would, or stop
    /// failing, for tests.
    #[cfg(feature = "test-util")]
    pub fn fail_is_ancestor_for_tests(&self, on: bool) {
        self.fail_is_ancestor
            .store(on, std::sync::atomic::Ordering::SeqCst);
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
        if user.is_private() {
            return Err(GitError::Refused("cannot feed a private history".into()));
        }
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
        self.copy_attributes(user)
    }

    /// Copies the user's attribute files that apply outside the tree, keeping git's order of
    /// precedence (Ruling 48): the repo's `info/attributes`, which outranks every
    /// `.gitattributes`, becomes this repo's `info/attributes`; the global
    /// `core.attributesFile`, which ranks below them, becomes this work tree's
    /// [`HarnessRepo::global_attributes`] copy, which this repo's `check-attr` reads as its
    /// `core.attributesFile` (review N3), so feeding another work tree leaves it alone. A file
    /// that exists but cannot be read fails the feed: its rules cannot be known.
    fn copy_attributes(&self, user: &UserRepo) -> Result<(), GitError> {
        let files = user.attribute_files()?;
        let read = |files: &[PathBuf]| -> Result<Vec<u8>, GitError> {
            let mut text = Vec::new();
            for f in files {
                match crate::capture::read_rules_file(f, ATTRIBUTES_CAP) {
                    Ok(Some(data)) => {
                        text.extend_from_slice(&data);
                        if !data.ends_with(b"\n") {
                            text.push(b'\n');
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(GitError::Refused(format!(
                            "{} cannot be read ({e}); its attributes cannot be checked",
                            f.display()
                        )));
                    }
                }
            }
            Ok(text)
        };
        // `attribute_files` lists the repo's `info/attributes` first, then the global file.
        let (repo, global) = files.split_at(files.len().min(1));
        let (repo, global) = (read(repo)?, read(global)?);
        let write = |to: PathBuf, bytes: &[u8]| -> Result<(), GitError> {
            let tmp = to.with_extension(format!("tmp-{}", std::process::id()));
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, &to)?;
            Ok(())
        };
        let info = self.path.join("info");
        fs::create_dir_all(&info)?;
        write(info.join("attributes"), &repo)?;
        write(self.global_attributes(user), &global)?;
        Ok(())
    }

    /// The copy of `user`'s work tree's global attributes file, written at its feed.
    pub fn global_attributes(&self, user: &UserRepo) -> PathBuf {
        self.path.join(format!(
            "{}-{}",
            crate::GLOBAL_ATTRIBUTES,
            user.worktree_hash()
        ))
    }

    /// Ruling 48 at a harness commit, for `user`'s work tree: of `paths`, those whose attributes at `source` (and in
    /// the copied `info/attributes`) make git convert content, each with the attributes that
    /// did. For a task capture, whose base is a harness commit the user's git may lack.
    pub fn conversion_attrs(
        &self,
        user: &UserRepo,
        paths: &[PathBuf],
        source: &GitSha,
    ) -> Result<std::collections::BTreeMap<PathBuf, String>, GitError> {
        let mut found: std::collections::BTreeMap<PathBuf, Vec<String>> = Default::default();
        if paths.is_empty() {
            return Ok(Default::default());
        }
        for (path, attr, value) in self.git.check_attr(
            &CONVERSION_ATTRS,
            paths,
            source,
            &self.global_attributes(user),
        )? {
            if converts(&attr, &value) {
                found
                    .entry(path)
                    .or_default()
                    .push(format!("{attr}={value}"));
            }
        }
        Ok(found.into_iter().map(|(p, v)| (p, v.join(" "))).collect())
    }

    /// A [`ConversionChecker`] at harness commit `source`, for a task capture's new files.
    pub fn conversion_checker(
        &self,
        user: &UserRepo,
        source: &GitSha,
    ) -> Result<ConversionChecker, GitError> {
        Ok(ConversionChecker {
            attrs: self.git.attr_checker(
                &CONVERSION_ATTRS,
                source,
                &self.global_attributes(user),
            )?,
        })
    }

    /// Creates the harness ref `name` (under `refs/fusor/`) at `sha`, so the objects a
    /// borrower relies on stay reachable. A pin is created only if absent: a name already in
    /// use is an error, so a reused name fails loudly rather than moving another borrower's base.
    pub fn pin(&self, name: &str, sha: &GitSha) -> Result<(), GitError> {
        self.update_ref(name, sha, None)
    }

    /// Writes, through `fast-import`, a root commit (no parent) whose tree is `base`'s tree
    /// without each of `drop`, and pins it as `pin` (under `refs/fusor/`), which must not
    /// exist yet: a task or gate checkout built from it never holds the dropped paths, nor any
    /// history that names them (Ruling S13). The same inputs give the same commit.
    pub fn filtered_commit(
        &self,
        base: &GitSha,
        drop: &[PathBuf],
        pin: &str,
    ) -> Result<GitSha, GitError> {
        check_ref_name(pin)?;
        if self.resolve(pin)?.is_some() {
            return Err(GitError::Refused(format!("{pin} is already in use")));
        }
        let tree = self
            .resolve(&format!("{base}^{{tree}}"))?
            .ok_or_else(|| GitError::Refused(format!("{base} is not a commit")))?;
        let (name, email) = HARNESS_IDENT;
        let message = FILTERED_MESSAGE;
        let mut s = format!(
            "commit {pin}\ncommitter {name} <{email}> 0 +0000\ndata {}\n{message}\
             M 040000 {tree} \"\"\n",
            message.len()
        )
        .into_bytes();
        for p in drop {
            s.extend_from_slice(b"D ");
            crate::capture::quote(p.as_os_str().as_bytes(), &mut s);
            s.push(b'\n');
        }
        let written = self.fast_import(&s);
        match (written, self.resolve(pin)) {
            (Ok(()), Ok(Some(sha))) => Ok(sha),
            (written, resolved) => {
                let _ = self.unpin(pin);
                Err(written.err().unwrap_or_else(|| match resolved {
                    Err(e) => e,
                    _ => GitError::Refused(format!("{pin} was not written")),
                }))
            }
        }
    }

    /// Check the fixed identity, timestamp and lack of parents used by
    /// `filtered_commit` before recovering an unfinished checkout.
    pub fn is_filtered_checkout(&self, commit: &GitSha) -> Result<bool, GitError> {
        let (name, email) = HARNESS_IDENT;
        let actual = self.git.run_str(&[
            "log",
            "-1",
            "--format=%H%n%P%n%ct%n%cn%n%ce%n%B",
            commit.as_str(),
            "--",
        ])?;
        Ok(actual
            == format!(
                "{commit}\n\n0\n{name}\n{email}\n{}",
                FILTERED_MESSAGE.trim_end()
            ))
    }

    /// Deletes a checkout's pin `name` and the pin of the filtered commit it was built from
    /// ([`crate::fusorignore::filtered_pin`]), if there is one: a task's and a gate run's
    /// cleanup.
    pub fn unpin_checkout(&self, name: &str) -> Result<(), GitError> {
        let base = self.unpin(name);
        let filtered = self.unpin(&crate::fusorignore::filtered_pin(name));
        base.and(filtered)
    }

    /// Deletes the harness ref `name` (under `refs/fusor/`).
    pub fn unpin(&self, name: &str) -> Result<(), GitError> {
        check_ref_name(name)?;
        if self.git.pinned.is_some() {
            return self.private_ref(name, None, None);
        }
        self.git.run_str(&["update-ref", "-d", name])?;
        Ok(())
    }

    /// Remove the lock a killed Fusor left on one of its own refs. Only a
    /// folder's private history has them: Fusor writes those refs itself.
    pub fn clear_stale_lock(&self, name: &str) -> Result<(), GitError> {
        if self.git.pinned.is_none() {
            return Ok(());
        }
        self.clear_private_lock(name)
    }

    /// Recovery must never mistake an alias (even a dangling one) for a
    /// session's own pin. Match the full name, without revision shorthand.
    pub fn direct_ref(&self, name: &str) -> Result<Option<GitSha>, GitError> {
        crate::capture::check_capture_ref(name)?;
        let args = ["symbolic-ref", "-q", "--no-recurse", "--", name].map(OsStr::new);
        let out = self.git.output(&args, None)?;
        if out.status.code() != Some(1) {
            return Err(GitError::Refused(format!(
                "cannot verify direct ref {name}"
            )));
        }
        Ok(self
            .for_each_ref(name)?
            .into_iter()
            .find_map(|(r, sha)| (r == name).then_some(sha)))
    }

    /// Remove a verified setup pin only if it still has the expected value.
    pub fn unpin_if(&self, name: &str, expected: &GitSha) -> Result<(), GitError> {
        if self.direct_ref(name)?.as_ref() != Some(expected) {
            return Err(GitError::Refused(format!("ref {name} changed")));
        }
        if self.git.pinned.is_some() {
            return self.private_ref(name, None, Some(expected));
        }
        self.git
            .run_str(&["update-ref", "--no-deref", "-d", name, expected.as_str()])?;
        Ok(())
    }

    /// Points the harness ref `name` (under `refs/fusor/`) at `new`, only if it is now at
    /// `old`, or, with `old` `None`, only if it does not exist yet. An `Err` means the ref was
    /// elsewhere and nothing changed.
    pub fn update_ref(
        &self,
        name: &str,
        new: &GitSha,
        old: Option<&GitSha>,
    ) -> Result<(), GitError> {
        check_ref_name(name)?;
        if self.git.pinned.is_some() {
            return self.private_ref(name, Some(new), old);
        }
        let absent = "0".repeat(new.as_str().len());
        let old = old.map_or(absent.as_str(), GitSha::as_str);
        self.git
            .run_str(&["update-ref", "--no-deref", name, new.as_str(), old])?;
        Ok(())
    }

    /// The object `rev` names (`rev-parse --verify`), or `None` if it names nothing. `rev` is a
    /// ref name or revision expression and may not start with `-`.
    pub fn resolve(&self, rev: &str) -> Result<Option<GitSha>, GitError> {
        if rev.is_empty() || rev.starts_with('-') {
            return Err(GitError::Refused(format!("{rev:?} is not a revision")));
        }
        let args = ["rev-parse", "--verify", "-q", "--end-of-options", rev].map(OsStr::new);
        let out = self.git.output(&args, None)?;
        if !out.status.success() {
            return Ok(None);
        }
        let line = runner::stdout_line(&out, "rev-parse")?;
        GitSha::parse(&line)
            .map(Some)
            .map_err(|_| GitError::Output {
                argv: vec!["rev-parse".into(), rev.into()],
                detail: line,
            })
    }

    /// The commits on `tip`'s first-parent chain down to, not including, `base`, newest
    /// first, at most `max` of them: one `git rev-list --first-parent`.
    pub fn first_parents_since(
        &self,
        tip: &GitSha,
        base: &GitSha,
        max: usize,
    ) -> Result<Vec<GitSha>, GitError> {
        let not_base = format!("^{base}");
        let max = format!("--max-count={max}");
        let args = [
            "rev-list",
            "--first-parent",
            max.as_str(),
            tip.as_str(),
            not_base.as_str(),
        ]
        .map(OsStr::new);
        let out = self.git.output(&args, None)?;
        if !out.status.success() {
            return Err(runner::failed(
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
                &out,
            ));
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| GitSha::parse(l.trim()).map_err(|e| GitError::Refused(e.to_string())))
            .collect()
    }

    /// Whether commit `a` is an ancestor of commit `b`, or `b` itself (`merge-base
    /// --is-ancestor`). Exit 0 is `true` and exit 1 `false`; anything else, such as a missing
    /// object, is an error, never `false`.
    pub fn is_ancestor(&self, a: &GitSha, b: &GitSha) -> Result<bool, GitError> {
        #[cfg(feature = "test-util")]
        if self
            .fail_is_ancestor
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(GitError::Refused("test: is_ancestor fails".into()));
        }
        let args = ["merge-base", "--is-ancestor", a.as_str(), b.as_str()].map(OsStr::new);
        let out = self.git.output(&args, None)?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(runner::failed(
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
                &out,
            )),
        }
    }

    /// Every ref under `prefix` (which must start with `refs/`), as `(name, object)`.
    pub fn for_each_ref(&self, prefix: &str) -> Result<Vec<(String, GitSha)>, GitError> {
        if !prefix.starts_with("refs/") {
            return Err(GitError::Refused(format!("{prefix:?} is not a ref prefix")));
        }
        let out = self.git.run_str(&[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "--end-of-options",
            prefix,
        ])?;
        out.lines()
            .map(|l| {
                let parsed = l
                    .split_once(' ')
                    .and_then(|(sha, name)| Some((name.to_owned(), GitSha::parse(sha).ok()?)));
                parsed.ok_or_else(|| GitError::Output {
                    argv: vec!["for-each-ref".into(), prefix.into()],
                    detail: l.to_owned(),
                })
            })
            .collect()
    }

    /// Writes `bytes` as a blob (`hash-object -w --no-filters --stdin`) and returns its ID,
    /// in the harness repo's format.
    pub fn hash_blob(&self, bytes: &[u8]) -> Result<GitSha, GitError> {
        let args = ["hash-object", "-w", "--no-filters", "--stdin"].map(OsStr::new);
        let out = self.git.run(&args, Some(bytes))?;
        parse_sha(&out, "hash-object")
    }

    /// A three-way merge of trees in the harness repo (`merge-tree --write-tree` with
    /// `base` as the merge base). The result's tree holds conflict markers where it is not
    /// clean. Exit 0 is clean and exit 1 conflicted, whatever paths are listed.
    pub fn merge_tree(
        &self,
        base: &GitSha,
        ours: &GitSha,
        theirs: &GitSha,
    ) -> Result<MergeTree, GitError> {
        let base_arg = format!("--merge-base={base}");
        let args = [
            "merge-tree",
            "--write-tree",
            "-z",
            "--name-only",
            &base_arg,
            ours.as_str(),
            theirs.as_str(),
        ]
        .map(OsStr::new);
        let out = self.git.output(&args, None)?;
        let clean = match out.status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => {
                return Err(runner::failed(
                    args.iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect(),
                    &out,
                ));
            }
        };
        let bad = || GitError::Output {
            argv: vec!["merge-tree".into()],
            detail: String::from_utf8_lossy(&out.stdout).into_owned(),
        };
        // `<tree> NUL`, then on a conflict the conflicted paths each `NUL`-ended and an empty
        // field, then each message as `<n> NUL <path>... NUL <type> NUL <text> NUL`.
        let mut fields = out.stdout.split(|b| *b == 0);
        let tree = fields.next().unwrap_or_default();
        let tree = std::str::from_utf8(tree)
            .ok()
            .and_then(|t| GitSha::parse(t).ok())
            .ok_or_else(bad)?;
        let mut conflicts: Vec<PathBuf> = Vec::new();
        if !clean {
            for f in fields.by_ref() {
                if f.is_empty() {
                    break;
                }
                conflicts.push(PathBuf::from(OsStr::from_bytes(f)));
            }
            while let Some(n) = fields.next() {
                if n.is_empty() {
                    continue;
                }
                let n: usize = std::str::from_utf8(n)
                    .ok()
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(bad)?;
                for _ in 0..n {
                    let p = fields.next().ok_or_else(bad)?;
                    conflicts.push(PathBuf::from(OsStr::from_bytes(p)));
                }
                // The conflict type and the message text.
                fields.next().ok_or_else(bad)?;
                fields.next().ok_or_else(bad)?;
            }
        }
        conflicts.sort();
        conflicts.dedup();
        Ok(MergeTree {
            tree,
            clean,
            conflicts,
        })
    }

    /// The entries that differ between trees (or commits) `old` and `new`, recursively and
    /// without rename or copy detection (`diff-tree -r -z --no-renames --raw`).
    pub fn diff_tree(&self, old: &GitSha, new: &GitSha) -> Result<Vec<TreeChange>, GitError> {
        let mut changes = Vec::new();
        self.visit_diff_tree(old, new, |change| {
            changes.push(change);
            Ok(())
        })?;
        Ok(changes)
    }

    /// Visit each record as it is parsed so a snapshot comparison can stop early.
    pub(crate) fn visit_diff_tree(
        &self,
        old: &GitSha,
        new: &GitSha,
        visit: impl FnMut(TreeChange) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--raw",
            old.as_str(),
            new.as_str(),
        ]
        .map(OsStr::new);
        crate::diff::read_diff(self, &args, |stdout| {
            Self::parse_diff_tree(io::BufReader::new(stdout), visit)?;
            Ok(Some(()))
        })?;
        Ok(())
    }

    fn parse_diff_tree(
        reader: impl io::BufRead,
        mut visit: impl FnMut(TreeChange) -> Result<(), GitError>,
    ) -> Result<(), GitError> {
        let bad = |detail: &[u8]| GitError::Output {
            argv: vec!["diff-tree".into()],
            detail: String::from_utf8_lossy(detail).into_owned(),
        };
        let mut fields = reader
            .split(0)
            .filter(|f| !matches!(f, Ok(s) if s.is_empty()));
        while let Some(meta) = fields.next().transpose()? {
            let path = fields.next().transpose()?.ok_or_else(|| bad(&meta))?;
            let meta = std::str::from_utf8(&meta).map_err(|_| bad(&meta))?;
            let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
            let [old_mode, new_mode, old_sha, new_sha, status] = parts[..] else {
                return Err(bad(meta.as_bytes()));
            };
            let mode = |m: &str| u32::from_str_radix(m, 8).map_err(|_| bad(meta.as_bytes()));
            let sha = |s: &str| GitSha::parse(s).map_err(|_| bad(meta.as_bytes()));
            visit(TreeChange {
                old_mode: mode(old_mode)?,
                new_mode: mode(new_mode)?,
                old_sha: sha(old_sha)?,
                new_sha: sha(new_sha)?,
                status: status.chars().next().ok_or_else(|| bad(meta.as_bytes()))?,
                path: PathBuf::from(OsStr::from_bytes(&path)),
            })?;
        }
        Ok(())
    }

    /// Writes an unsigned commit of `tree` with `parents` and `message`, authored and
    /// committed by [`HARNESS_IDENT`], and returns its ID.
    pub fn commit_tree(
        &self,
        tree: &GitSha,
        parents: &[GitSha],
        message: &str,
    ) -> Result<GitSha, GitError> {
        let (name, email) = HARNESS_IDENT;
        let name = format!("user.name={name}");
        let email = format!("user.email={email}");
        // `useConfigOnly`: never guess an identity from the host, so this behaves the same on
        // every machine.
        let mut args: Vec<&str> = vec![
            "-c",
            "user.useConfigOnly=true",
            "-c",
            &name,
            "-c",
            &email,
            "commit-tree",
            "--no-gpg-sign",
            tree.as_str(),
        ];
        for p in parents {
            args.extend(["-p", p.as_str()]);
        }
        let args: Vec<&OsStr> = args.into_iter().map(OsStr::new).collect();
        let out = self.git.run(&args, Some(message.as_bytes()))?;
        parse_sha(&out, "commit-tree")
    }

    /// Runs `git fast-import --quiet` on `stream`, with `core.protectHFS` and
    /// `core.protectNTFS` on. The stream may not set options: an `option` or `feature`
    /// command anywhere outside a `data` payload is refused before git runs, so a stream cannot
    /// name a marks or pack-edges file, and so is a `commit` or `reset` of a ref outside
    /// `refs/fusor/` and any `tag` (which writes `refs/tags/`). Callers still own the rest of the framing (C-quoted
    /// paths in `M` lines, exact `data` lengths).
    ///
    /// It runs with `--done`, and `done` is written after `stream`, so a stream cut short
    /// fails rather than committing what it holds. A failed run's crash report is removed.
    pub fn fast_import(&self, stream: &[u8]) -> Result<(), GitError> {
        check_fast_import_stream(stream)?;
        let mut p = self.fast_import_process()?;
        let written = p.input().write_all(stream).and_then(|()| {
            let end: &[u8] = if stream.is_empty() || stream.ends_with(b"\n") {
                b"done\n"
            } else {
                b"\ndone\n"
            };
            p.input().write_all(end)
        });
        // A write error means git stopped reading; its exit says why.
        p.finish()?;
        written.map_err(GitError::Io)
    }

    /// Deletes unreachable loose objects, and temp packs left by killed `fast-import` runs,
    /// older than `expire_secs` (`git prune --expire`). It removes loose objects only:
    /// unreachable objects inside a finished pack stay until a `git repack -ad`. Crate-private,
    /// for later tasks: run it only when nothing else writes the harness repo (no capture,
    /// fetch or import in flight) and with every borrower's pin in place, or it deletes objects
    /// a running writer has not yet referenced.
    #[allow(dead_code)]
    pub(crate) fn prune_unreachable(&self, expire_secs: u64) -> Result<(), GitError> {
        let expire = format!("--expire={expire_secs}.seconds.ago");
        self.git.run_str(&["prune", "--no-progress", &expire])?;
        Ok(())
    }

    /// Starts `git fast-import --quiet --done`, with `core.protectHFS` and `core.protectNTFS`
    /// on, for a caller in this crate that writes its stream as it goes and ends it with
    /// `done`. Unlike [`HarnessRepo::fast_import`], nothing checks the stream: the caller builds
    /// every line itself. A failed run's crash report is removed from the harness repo.
    pub(crate) fn fast_import_process(&self) -> Result<FastImport, GitError> {
        self.start_import(std::process::Stdio::null())
    }

    /// Only for Stream::private_commit, which issues exactly one get-mark.
    pub(crate) fn private_import(&self) -> Result<FastImport, GitError> {
        self.start_import(std::process::Stdio::piped())
    }

    fn start_import(&self, stdout: std::process::Stdio) -> Result<FastImport, GitError> {
        let args = [
            "-c",
            "core.protectHFS=true",
            "-c",
            "core.protectNTFS=true",
            "fast-import",
            "--quiet",
            // A stream must end with `done`; one cut short fails and writes no ref.
            "--done",
        ]
        .map(OsStr::new);
        let mut child = self.git.spawn(&args, stdout)?;
        let stdin = child.stdin.take().map(std::io::BufWriter::new);
        let stderr = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
                buf
            })
        });
        Ok(FastImport {
            child: Some(child),
            stdin,
            stderr,
            git: self.git.clone(),
            closed: NoInput,
        })
    }

    /// The ID `bytes` would have as a blob, without writing it.
    #[cfg(test)]
    pub(crate) fn hash_object_id(&self, bytes: &[u8]) -> GitSha {
        let args = ["hash-object", "--no-filters", "--stdin"].map(OsStr::new);
        parse_sha(&self.git.run(&args, Some(bytes)).unwrap(), "hash-object").unwrap()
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

    /// The sizes in bytes of the blobs `shas`, in their order, from one process and without
    /// reading them (`cat-file --batch-check`).
    pub fn blob_sizes(&self, shas: &[&GitSha]) -> Result<Vec<u64>, GitError> {
        let mut names = String::new();
        for sha in shas {
            names.push_str(sha.as_str());
            names.push('\n');
        }
        let args = ["cat-file", "--batch-check"].map(OsStr::new);
        let out = self.git.run(&args, Some(names.as_bytes()))?.stdout;
        let text = String::from_utf8_lossy(&out);
        let mut lines = text.lines();
        let sizes = shas.iter().map(|sha| {
            // `<sha> blob <size>`
            let line = lines.next().unwrap_or_default();
            line.strip_prefix(sha.as_str())
                .and_then(|l| l.strip_prefix(" blob ")?.parse().ok())
                .ok_or_else(|| GitError::Output {
                    argv: vec!["cat-file --batch-check".into()],
                    detail: format!("no blob {}", sha.as_str()),
                })
        });
        sizes.collect()
    }

    /// The contents of `shas`, in their order, from one process (`cat-file --batch`). It holds
    /// them all in memory, so check [`Self::blob_sizes`] first.
    pub fn read_blobs(&self, shas: &[&GitSha]) -> Result<Vec<Vec<u8>>, GitError> {
        let mut names = String::new();
        for sha in shas {
            names.push_str(sha.as_str());
            names.push('\n');
        }
        let args = ["cat-file", "--batch"].map(OsStr::new);
        let out = self.git.run(&args, Some(names.as_bytes()))?.stdout;
        let mut rest = out.as_slice();
        let mut blobs = Vec::with_capacity(shas.len());
        for sha in shas {
            // `<sha> blob <size>`, the content and a newline.
            let blob = (|| {
                let end = rest.iter().position(|b| *b == b'\n')?;
                let header = std::str::from_utf8(&rest[..end]).ok()?;
                let size = header.strip_prefix(sha.as_str())?.strip_prefix(" blob ")?;
                let size: usize = size.parse().ok()?;
                let blob = rest.get(end + 1..)?.get(..size)?;
                rest = rest.get(end + 1 + size..)?.strip_prefix(b"\n")?;
                Some(blob.to_vec())
            })();
            blobs.push(blob.ok_or_else(|| GitError::Output {
                argv: vec!["cat-file --batch".into()],
                detail: format!("no blob {}", sha.as_str()),
            })?);
        }
        Ok(blobs)
    }

    /// The size in bytes of the blob `sha`, without reading it (`cat-file -s`).
    pub fn blob_size(&self, sha: &GitSha) -> Result<u64, GitError> {
        let args = [
            OsStr::new("cat-file"),
            OsStr::new("-s"),
            OsStr::new(sha.as_str()),
        ];
        let out = self.git.run(&args, None)?;
        let line = runner::stdout_line(&out, "cat-file -s")?;
        line.parse().map_err(|_| GitError::Output {
            argv: vec!["cat-file -s".into()],
            detail: line,
        })
    }

    /// Every non-tree entry of `tree` (a tree or commit), recursively (`ls-tree -r -z
    /// --full-tree`).
    pub fn ls_tree(&self, tree: &GitSha) -> Result<Vec<TreeEntry>, GitError> {
        let args = ["ls-tree", "-r", "-z", "--full-tree", tree.as_str()].map(OsStr::new);
        self.ls_tree_args(&args)
    }

    /// The entry of `tree` (a tree or commit) at each of `paths` that exists, each path taken
    /// literally (`--literal-pathspecs`, so `*` or `:(glob)` match only themselves). A path
    /// naming a directory gives its own `tree` entry, never its children (no `-r`), and a path
    /// through a link names nothing. No paths lists nothing.
    pub fn ls_tree_paths(
        &self,
        tree: &GitSha,
        paths: &[&Path],
    ) -> Result<Vec<TreeEntry>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let mut args: Vec<&OsStr> = ["--literal-pathspecs", "ls-tree", "-z", "--full-tree"]
            .map(OsStr::new)
            .to_vec();
        args.push(OsStr::new(tree.as_str()));
        args.push(OsStr::new("--"));
        args.extend(paths.iter().map(|p| p.as_os_str()));
        self.ls_tree_args(&args)
    }

    fn ls_tree_args(&self, args: &[&OsStr]) -> Result<Vec<TreeEntry>, GitError> {
        let out = self.git.run(args, None)?;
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

/// A running `git fast-import` (see [`HarnessRepo::fast_import_process`]). Dropping it without
/// [`FastImport::finish`] kills it, like [`FastImport::kill`].
pub(crate) struct FastImport {
    child: Option<std::process::Child>,
    stdin: Option<std::io::BufWriter<std::process::ChildStdin>>,
    stderr: Option<std::thread::JoinHandle<Vec<u8>>>,
    git: HarnessGit,
    closed: NoInput,
}

impl FastImport {
    /// The process's input. A write error means it has stopped reading; [`FastImport::finish`]
    /// then says why.
    pub(crate) fn input(&mut self) -> &mut dyn std::io::Write {
        match self.stdin.as_mut() {
            Some(w) => w,
            None => &mut self.closed,
        }
    }

    /// The single mark fits in the pipe even before we start reading.
    pub(crate) fn finish_mark(mut self) -> Result<GitSha, GitError> {
        let out = self
            .child
            .as_mut()
            .and_then(|c| c.stdout.take())
            .ok_or_else(|| GitError::Refused("missing import output".into()))?;
        self.finish()?;
        let id = io::read_to_string(out)?;
        GitSha::parse(id.trim_end())
            .map_err(|_| GitError::Refused("invalid private commit ID".into()))
    }

    /// Ends the input and waits. A non-zero exit is [`GitError::Failed`] with git's stderr,
    /// and its crash report is removed.
    pub(crate) fn finish(mut self) -> Result<(), GitError> {
        let flushed = match self.stdin.take() {
            Some(mut w) => std::io::Write::flush(&mut w),
            None => Ok(()),
        };
        let (status, stderr) = self.wait()?;
        if !status.success() {
            return Err(GitError::Failed {
                argv: vec!["fast-import".into()],
                code: status.code(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            });
        }
        flushed.map_err(GitError::Io)
    }

    /// Kills the process before it can finish, so it keeps nothing it was sent: it writes its
    /// pack to a temp file and makes it part of the repo only at a clean end, and a kill leaves
    /// no ref. What a kill can leave is that temp file (`objects/pack/tmp_pack_*`), which
    /// [`HarnessRepo::prune_unreachable`] removes. (Closing the input instead would not do: on
    /// a stream without `done`, fast-import dies but still keeps the objects it was sent.)
    pub(crate) fn kill(mut self) {
        self.kill_now();
    }

    fn kill_now(&mut self) {
        // Kill first: closing the input first would let fast-import see EOF and keep what it
        // has before the signal lands.
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
        drop(self.stdin.take());
        let _ = self.wait();
    }

    /// Closes the input and reaps the process, removing any crash report it left.
    fn wait(&mut self) -> Result<(std::process::ExitStatus, Vec<u8>), GitError> {
        drop(self.stdin.take());
        let Some(mut child) = self.child.take() else {
            return Err(GitError::Refused("fast-import already finished".into()));
        };
        let status = child.wait();
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        // git names the report after the process, in the repo it was importing into.
        let report = format!("fast_import_crash_{}", child.id());
        if let Some(dir) = &self.git.pinned {
            let _ = rustix::fs::unlinkat(dir.fd(), report, rustix::fs::AtFlags::empty());
        } else {
            let _ = fs::remove_file(self.git.git_dir().join(report));
        }
        Ok((status?, stderr))
    }
}

impl Drop for FastImport {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.kill_now();
        }
    }
}

/// The input of a [`FastImport`] whose input is already closed.
struct NoInput;

impl std::io::Write for NoInput {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn parse_sha(out: &std::process::Output, what: &str) -> Result<GitSha, GitError> {
    let line = runner::stdout_line(out, what)?;
    GitSha::parse(&line).map_err(|_| GitError::Output {
        argv: vec![what.to_owned()],
        detail: line,
    })
}

/// Refuses an `option` or `feature` command, a `tag`, and a `commit` or `reset` of a ref
/// outside `refs/fusor/`, anywhere outside `data` payloads. Payloads are skipped by
/// their framing: `data <n>` skips `n` bytes, `data <<END` skips to the `END` line.
pub(crate) fn check_fast_import_stream(stream: &[u8]) -> Result<(), GitError> {
    let refuse = |detail: &str| {
        Err(GitError::Refused(format!(
            "a fast-import stream may not {detail}"
        )))
    };
    let mut rest = stream;
    while !rest.is_empty() {
        let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let line = &rest[..end];
        rest = rest.get(end + 1..).unwrap_or_default();
        let word = line.split(|b| *b == b' ').next().unwrap_or_default();
        if word == b"option" || word == b"feature" {
            return refuse("set options or features");
        }
        // `tag <name>` always writes `refs/tags/<name>`, outside `refs/fusor/`.
        if word == b"tag" {
            return refuse("write a tag");
        }
        if (word == b"commit" || word == b"reset")
            && !line[word.len()..].starts_with(b" refs/fusor/")
        {
            return refuse("write a ref outside refs/fusor/");
        }
        let Some(len) = line.strip_prefix(b"data ") else {
            continue;
        };
        if let Some(delim) = len.strip_prefix(b"<<") {
            // Skip lines up to and including the delimiter line.
            loop {
                if rest.is_empty() {
                    return refuse("end inside a data block");
                }
                let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
                let found = &rest[..end] == delim;
                rest = rest.get(end + 1..).unwrap_or_default();
                if found {
                    break;
                }
            }
        } else {
            let n: usize = match std::str::from_utf8(len).ok().and_then(|n| n.parse().ok()) {
                Some(n) => n,
                None => return refuse("hold a malformed data length"),
            };
            if n > rest.len() {
                return refuse("end inside a data block");
            }
            rest = &rest[n..];
        }
    }
    Ok(())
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

pub(crate) fn check_ref_name(name: &str) -> Result<(), GitError> {
    if name.starts_with("refs/fusor/") {
        Ok(())
    } else {
        Err(GitError::Refused(format!(
            "{name} is not a harness ref under refs/fusor/"
        )))
    }
}

/// `git clone --bare --local --no-hardlinks --dissociate <user common dir> <tmp>`, isolated
/// like [`HarnessGit`]: a byte copy of the user's objects that shares no inode with them and
/// copies neither the user's hooks nor their config. A user repo made with `clone --shared`
/// borrows objects through its own alternates, which a local clone would inherit; pins could
/// not keep those alive against a prune in the repo they come from. `--dissociate` copies them
/// in and drops the alternates.
fn clone_into(fusor_dir: &Path, user: &UserRepo, tmp: &Path) -> Result<(), GitError> {
    let repos = tmp.parent().unwrap_or(tmp);
    let mut cmd = runner::base_command(repos);
    runner::isolate(&mut cmd, &runner::empty_home(fusor_dir)?);
    cmd.args([
        "clone",
        "--bare",
        "--local",
        "--no-hardlinks",
        "--dissociate",
        "--quiet",
    ])
    .arg(user.common_dir())
    .arg(tmp);
    runner::run_checked(cmd, None)?;
    Ok(())
}

/// The bytes in every object directory `objects` borrows through `info/alternates`, following
/// chained alternates (as git does, to a depth of 5) and counting each directory once. A
/// relative line is read against the directory that lists it. Unreadable entries count as 0.
fn borrowed_object_bytes(objects: &Path) -> u64 {
    fn alternates_of(objects: &Path) -> Vec<PathBuf> {
        let Ok(text) = fs::read_to_string(objects.join("info/alternates")) else {
            return Vec::new();
        };
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let p = objects.join(l);
                p.canonicalize().unwrap_or(p)
            })
            .collect()
    }
    fn dir_bytes(dir: &Path) -> u64 {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => dir_bytes(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
                _ => 0,
            })
            .sum()
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut frontier = alternates_of(objects);
    let mut total = 0;
    for _ in 0..5 {
        let mut next = Vec::new();
        for dir in frontier {
            if seen.insert(dir.clone()) {
                total += dir_bytes(&dir);
                next.extend(alternates_of(&dir));
            }
        }
        frontier = next;
    }
    total
}

/// Checks that a new harness repo borrows no objects: it has no `objects/info/alternates`,
/// and every object reachable from its refs is its own (`fsck --connectivity-only`, which
/// walks the graph without re-hashing every blob, once per harness repo).
fn require_self_contained(git: &HarnessGit) -> Result<(), GitError> {
    let alternates = git.git_dir().join("objects/info/alternates");
    if alternates.exists() {
        return Err(GitError::Refused(format!(
            "the new harness repo still borrows objects ({})",
            alternates.display()
        )));
    }
    git.run_str(&[
        "fsck",
        "--connectivity-only",
        "--no-dangling",
        "--no-progress",
    ])?;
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
pub(crate) fn free_bytes(path: &Path) -> io::Result<u64> {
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

#[cfg(test)]
mod tests {
    //! The hardening on harness git that only crate-private calls can probe.

    use std::ffi::OsStr;
    use std::path::Path;
    use std::process::Command;

    use super::HarnessRepo;
    use crate::runner::UserEnv;
    use crate::user_repo::UserRepo;

    fn git(dir: &Path, home: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "A")
            .env("GIT_AUTHOR_EMAIL", "a@example.com")
            .env("GIT_COMMITTER_NAME", "A")
            .env("GIT_COMMITTER_EMAIL", "a@example.com")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A harness repo fed from a one-commit user repo, under `tmp`.
    fn harness(tmp: &Path) -> HarnessRepo {
        let home = tmp.join("home");
        let repo = tmp.join("u");
        std::fs::create_dir_all(&home).unwrap();
        git(tmp, &home, &["init", "-q", "u"]);
        git(
            &repo,
            &home,
            &["commit", "-q", "--allow-empty", "-m", "first"],
        );
        let user = UserRepo::discover_with(&repo, UserEnv::isolated(&home)).unwrap();
        HarnessRepo::open_or_create(&tmp.join("fusor"), &user).unwrap()
    }

    fn stderr_of(h: &HarnessRepo, args: &[&str]) -> String {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let out = h.git.output(&args, None).unwrap();
        assert!(!out.status.success(), "{args:?} succeeded");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    #[test]
    fn harness_git_allows_no_transport_but_local_files() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let h = harness(&tmp);
        for url in [
            "https://example.invalid/x.git",
            "ssh://example.invalid/x.git",
            "probe::anything",
            "ext::sh -c touch% /tmp/fusor-ext-probe",
        ] {
            let err = stderr_of(&h, &["fetch", url, "HEAD"]);
            assert!(err.contains("not allowed"), "{url}: {err}");
        }
    }

    #[test]
    fn a_failed_streamed_fast_import_leaves_no_crash_report_or_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let h = harness(&tmp);
        let missing = "1".repeat(40);
        let mut fi = h.fast_import_process().unwrap();
        // `from` a commit that does not exist: fast-import dies mid-stream, after its crash
        // handler is in place, so it writes a report.
        write!(
            fi.input(),
            "commit refs/fusor/x\ncommitter a <a@b> 0 +0000\ndata 0\nfrom {missing}\n\n"
        )
        .unwrap();
        let err = fi.finish().unwrap_err();
        assert!(err.to_string().contains("not a valid commit"), "{err}");
        let crashes: Vec<_> = std::fs::read_dir(h.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("fast_import_crash"))
            .collect();
        assert!(crashes.is_empty(), "{crashes:?}");
        assert_eq!(h.resolve("refs/fusor/x").unwrap(), None);
    }

    fn files_named(dir: &Path, prefix: &str) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(prefix))
            .collect()
    }

    #[test]
    fn a_truncated_stream_writes_no_ref() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let h = harness(&tmp);
        let head = h.resolve("HEAD").unwrap().unwrap();
        // A whole commit, cut off before `done`: without `--done` git would commit it.
        let stream = format!(
            "commit refs/fusor/cut\ncommitter a <a@b> 0 +0000\ndata 0\nfrom {head}\n\
             M 100644 inline f\ndata 2\nx\n\n"
        );
        let mut fi = h.fast_import_process().unwrap();
        fi.input().write_all(stream.as_bytes()).unwrap();
        let err = fi.finish().unwrap_err();
        assert!(err.to_string().contains("stream ends early"), "{err}");
        assert_eq!(h.resolve("refs/fusor/cut").unwrap(), None);
        assert!(files_named(h.path(), "fast_import_crash").is_empty());
        // The checked entry point ends the stream itself, so the same stream commits there.
        h.fast_import(stream.as_bytes()).unwrap();
        assert!(h.resolve("refs/fusor/cut").unwrap().is_some());
        // A checked stream that fails mid-way leaves no crash report either.
        let bad = format!(
            "commit refs/fusor/bad\ncommitter a <a@b> 0 +0000\ndata 0\nfrom {}\n\n",
            "1".repeat(head.as_str().len())
        );
        assert!(h.fast_import(bad.as_bytes()).is_err());
        assert!(files_named(h.path(), "fast_import_crash").is_empty());
    }

    #[test]
    fn a_killed_import_keeps_nothing_and_prune_removes_its_leftovers() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let h = harness(&tmp);
        // A blob that does not compress and is larger than git's pack write buffer, so the
        // temp pack holds data only once fast-import is reading the blob into it.
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let blob: Vec<u8> = (0..1024 * 1024)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect();
        let mut fi = h.fast_import_process().unwrap();
        fi.input()
            .write_all(format!("blob\nmark :1\ndata {}\n", blob.len()).as_bytes())
            .unwrap();
        fi.input().write_all(&blob).unwrap();
        fi.input().write_all(b"\n").unwrap();
        fi.input().flush().unwrap();
        // Waits, boundedly, for that rather than for a fixed time (final carries audit).
        let pack = h.path().join("objects/pack");
        let written = || {
            std::fs::read_dir(&pack)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| {
                    e.file_name().to_string_lossy().starts_with("tmp_pack_")
                        && e.metadata().is_ok_and(|m| m.len() > 0)
                })
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !written() {
            assert!(
                std::time::Instant::now() < end,
                "fast-import never wrote the blob to its temp pack"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        fi.kill();
        let killed = h.hash_object_id(&blob);
        assert!(
            h.read_blob(&killed).is_err(),
            "the killed import's blob was kept"
        );
        let orphan = h.hash_blob(b"orphan\n").unwrap();
        assert!(
            !files_named(&pack, "tmp_pack_").is_empty(),
            "no temp pack to prune"
        );
        h.prune_unreachable(0).unwrap();
        assert!(
            h.read_blob(&orphan).is_err(),
            "the orphan blob survived the prune"
        );
        assert!(files_named(&pack, "tmp_pack_").is_empty());
        let head = h.resolve("HEAD").unwrap().unwrap();
        h.ls_tree(&head).unwrap();
    }

    #[test]
    fn harness_commits_are_never_signed() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let h = harness(&tmp);
        // Even with signing asked for in the harness repo's own config, and a marker
        // program as gpg, commit_tree writes an unsigned commit and runs nothing.
        let marker = tmp.join("gpg-ran");
        let gpg = tmp.join("gpg");
        std::fs::write(
            &gpg,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(
            &gpg,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .unwrap();
        h.git
            .run_str(&["config", "commit.gpgSign", "true"])
            .unwrap();
        h.git
            .run_str(&["config", "gpg.program", gpg.to_str().unwrap()])
            .unwrap();
        let head = h.resolve("HEAD").unwrap().unwrap();
        let tree = h.resolve(&format!("{head}^{{tree}}")).unwrap().unwrap();
        h.commit_tree(&tree, &[head], "unsigned\n").unwrap();
        // A signed commit-tree, if anything asked for one, runs the inert program instead.
        // The identity is explicit, and `useConfigOnly` stops git guessing one from the host
        // (macOS can, a CI runner cannot), so this reaches signing everywhere.
        let err = stderr_of(
            &h,
            &[
                "-c",
                "user.useConfigOnly=true",
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.com",
                "commit-tree",
                "-S",
                tree.as_str(),
            ],
        );
        assert!(err.contains("gpg"), "{err}");
        assert!(!marker.exists(), "the configured gpg ran");
    }
}
