//! Hand-built borrower checkouts (Spike 17, Decision 2) and the git that builds them.
//!
//! A borrower borrows the harness repo's objects through `objects/info/alternates`, owns none of
//! its files and holds one ref, `refs/heads/task`, at a base pinned in the harness repo. Its git
//! runs only here, through [`BorrowerGit`], which only a [`FreshBorrower`] holds. Handing the
//! checkout over consumes it, so no harness git can run on a directory another process has
//! touched (rule 3).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fusor_protocol::task::GitSha;

use crate::fusorignore::SessionIgnore;
use crate::harness::{HarnessRepo, ObjectFormat};
use crate::runner::{self, GitError, git_dir_arg};
use crate::task_fs::{self, TasksRoot};

/// Runs the checkout recipe in a fresh borrower directory: `--git-dir=<dir>/.git
/// --work-tree=<dir>`, isolated like `HarnessGit`, with `core.protectHFS` and `core.protectNTFS`
/// on. Crate-private, constructed only in this module, and owned by a [`FreshBorrower`].
#[derive(Debug)]
pub(crate) struct BorrowerGit {
    dir: PathBuf,
    empty_home: PathBuf,
}

impl BorrowerGit {
    fn command(&self) -> Command {
        let mut cmd = runner::base_command(&self.dir);
        runner::isolate(&mut cmd, &self.empty_home);
        cmd
    }

    /// `git init --template= --object-format=<format> <dir>`, with neither `--git-dir` nor
    /// `--work-tree`: with `--git-dir` set, `init` would re-initialise that repo instead.
    fn init(&self, format: ObjectFormat) -> Result<(), GitError> {
        let mut cmd = self.command();
        cmd.args(["init", "--quiet", "--template="])
            .arg(format!("--object-format={}", format.as_str()))
            .arg(&self.dir);
        runner::run_checked(cmd, None)?;
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<(), GitError> {
        let mut cmd = self.command();
        let mut work_tree = std::ffi::OsString::from("--work-tree=");
        work_tree.push(&self.dir);
        cmd.args(["-c", "core.protectHFS=true", "-c", "core.protectNTFS=true"])
            .arg(git_dir_arg(&self.dir.join(".git")))
            .arg(work_tree)
            .args(args.iter().map(OsStr::new));
        runner::run_checked(cmd, None)?;
        Ok(())
    }
}

/// A borrower built by the harness that no other process has touched yet.
#[derive(Debug)]
pub struct FreshBorrower {
    dir: PathBuf,
    base: GitSha,
    collisions: Vec<Vec<PathBuf>>,
    _git: BorrowerGit,
}

/// A borrower handed over to its user. It has no method that runs git (rule 3).
#[derive(Debug)]
pub struct Borrower {
    dir: PathBuf,
    base: GitSha,
    collisions: Vec<Vec<PathBuf>>,
}

impl FreshBorrower {
    /// Builds a checkout of `at` in the new directory `dir`, under the tasks root `root`
    /// (build `dir` from [`TasksRoot::path`]). `dir` is created with [`task_fs::create_private_dir`], which fails if it exists
    /// in any form, if any directory between `root` and it is a link, or if it is not under
    /// `root` (Rulings 71 and 76). Then, in Spike 17's order: pin `at` as `pin` in the harness
    /// repo; `init` with the harness repo's object format; the alternates line; the `shallow`
    /// copy if the harness repo is shallow; `update-ref refs/heads/task`; `symbolic-ref HEAD`;
    /// `checkout -f task`. A failure after the directory is made removes it and the pin.
    pub fn build(
        harness: &HarnessRepo,
        root: &TasksRoot,
        dir: &Path,
        pin: &str,
        at: &GitSha,
    ) -> Result<FreshBorrower, GitError> {
        FreshBorrower::build_filtered(harness, root, dir, pin, at, &[])
    }

    /// [`FreshBorrower::build`], with each of `drop` left out of the checkout (Ruling S13).
    /// With `drop` empty it is `build`. Otherwise, after `at` is pinned as `pin`, a root
    /// commit of `at`'s tree without `drop` is written and pinned as
    /// [`crate::fusorignore::filtered_pin`] of `pin` ([`HarnessRepo::filtered_commit`]), and
    /// `refs/heads/task` and the checkout are that commit, so neither `work/` nor its history
    /// holds a dropped path. The borrower's [`Borrower::base`] stays `at`, which captures are
    /// parented on. A failure removes both pins; a cleanup drops both with
    /// [`HarnessRepo::unpin_checkout`].
    pub fn build_filtered(
        harness: &HarnessRepo,
        root: &TasksRoot,
        dir: &Path,
        pin: &str,
        at: &GitSha,
        drop: &[PathBuf],
    ) -> Result<FreshBorrower, GitError> {
        let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(OsStr::to_str))
        else {
            return Err(GitError::Refused(format!(
                "{} is not a checkout directory path",
                dir.display()
            )));
        };
        let dir = task_fs::create_private_dir(root, parent, name).map_err(|e| {
            GitError::Refused(format!(
                "cannot create checkout directory {}: {e}{}",
                dir.display(),
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    " (it already exists)"
                } else {
                    ""
                }
            ))
        })?;
        let git = BorrowerGit {
            dir: dir.clone(),
            empty_home: harness.git().empty_home().to_path_buf(),
        };
        let mut pinned = false;
        let mut filtered_pin = None;
        let built = (|| {
            harness.pin(pin, at)?;
            pinned = true;
            // A private tree can be clean while its parents still contain
            // retired paths. Always give it a fresh root commit.
            let head = if drop.is_empty() && harness.git().pinned.is_none() {
                at.clone()
            } else {
                let fpin = crate::fusorignore::filtered_pin(pin);
                let c = harness.filtered_commit(at, drop, &fpin)?;
                filtered_pin = Some(fpin);
                c
            };
            let collisions = case_collisions(harness, &head)?;
            git.init(harness.hash_object_format())?;
            let alternates = format!("{}\n", harness.path().join("objects").display());
            task_fs::write_new(
                root,
                &dir,
                Path::new(".git/objects/info/alternates"),
                alternates.as_bytes(),
            )?;
            if harness.is_shallow() {
                let shallow = fs::read(harness.path().join("shallow"))?;
                task_fs::write_new(root, &dir, Path::new(".git/shallow"), &shallow)?;
            }
            git.run(&["update-ref", "refs/heads/task", head.as_str()])?;
            git.run(&["symbolic-ref", "HEAD", "refs/heads/task"])?;
            git.run(&["checkout", "--quiet", "-f", "task"])?;
            Ok(collisions)
        })();
        match built {
            Ok(collisions) => Ok(FreshBorrower {
                dir,
                base: at.clone(),
                collisions,
                _git: git,
            }),
            Err(e) => {
                if let Some(fpin) = &filtered_pin {
                    let _ = harness.unpin(fpin);
                }
                if pinned {
                    let _ = harness.unpin(pin);
                }
                let _ = task_fs::remove_tree(root, parent, name);
                Err(e)
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Hands the checkout over, giving up its git.
    pub fn hand_over(self) -> Borrower {
        Borrower {
            dir: self.dir,
            base: self.base,
            collisions: self.collisions,
        }
    }
}

impl Borrower {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The commit the checkout was built at, pinned in the harness repo.
    pub fn base(&self) -> &GitSha {
        &self.base
    }

    /// Base paths that collide on a case-insensitive filesystem, each group sorted. A repo
    /// problem, not the agent's change: on such a filesystem one of each group shows as
    /// modified from the start.
    pub fn case_collisions(&self) -> Vec<Vec<PathBuf>> {
        self.collisions.clone()
    }
}

/// Groups `at`'s paths by their case-folded form, read from the harness repo.
fn case_collisions(harness: &HarnessRepo, at: &GitSha) -> Result<Vec<Vec<PathBuf>>, GitError> {
    Ok(collisions_of(
        harness.ls_tree(at)?.into_iter().map(|e| e.path),
    ))
}

/// Groups `paths` and their directory prefixes by case-folded form and returns each group of
/// more than one distinct name, sorted. Prefixes count because a file `Foo` and a directory
/// `foo/` collide too.
fn collisions_of(paths: impl IntoIterator<Item = PathBuf>) -> Vec<Vec<PathBuf>> {
    let mut groups: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for path in paths {
        for prefix in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            let folded = crate::fold::fold_name(&prefix.to_string_lossy());
            groups
                .entry(folded)
                .or_default()
                .insert(prefix.to_path_buf());
        }
    }
    groups
        .into_values()
        .filter(|g| g.len() > 1)
        .map(|g| g.into_iter().collect())
        .collect()
}

/// Builds checkouts for tasks and gate runs. Plan 4 replaces it with snapshot copies.
pub trait CheckoutFactory: Send + Sync {
    fn checkout(&self, at: &GitSha, dir: &Path, pin: &str) -> Result<Borrower, GitError>;
}

/// The plan 1 factory: a fresh hand-built borrower per checkout. Each checkout leaves out
/// the tracked paths [`crate::fusorignore::checkout_drops`] names: the `.env` family always,
/// and what the session's `.fusorignore` lists once [`BorrowerFactory::with_ignore`] gave it
/// the matcher (Ruling S13).
#[derive(Debug, Clone)]
pub struct BorrowerFactory {
    harness: Arc<HarnessRepo>,
    tasks_root: TasksRoot,
    ignore: Option<Arc<SessionIgnore>>,
    user: Option<crate::UserRepo>,
}

impl BorrowerFactory {
    /// A factory building under `tasks_root`.
    pub fn new(harness: Arc<HarnessRepo>, tasks_root: &TasksRoot) -> BorrowerFactory {
        BorrowerFactory {
            harness,
            tasks_root: tasks_root.clone(),
            ignore: None,
            user: None,
        }
    }

    /// Refuse a checkout if its private base is no longer safe.
    pub fn with_user(mut self, user: crate::UserRepo) -> Self {
        self.user = Some(user);
        self
    }

    /// The factory, leaving out what `ignore` lists too.
    pub fn with_ignore(mut self, ignore: Arc<SessionIgnore>) -> BorrowerFactory {
        self.ignore = Some(ignore);
        self
    }
}

impl CheckoutFactory for BorrowerFactory {
    fn checkout(&self, at: &GitSha, dir: &Path, pin: &str) -> Result<Borrower, GitError> {
        if let Some(user) = &self.user
            && user.is_private()
        {
            user.check_base(&self.harness, at)?;
        }
        let drop = crate::fusorignore::checkout_drops(&self.harness, at, self.ignore.as_deref())?;
        Ok(
            FreshBorrower::build_filtered(&self.harness, &self.tasks_root, dir, pin, at, &drop)?
                .hand_over(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::collisions_of;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_file_colliding_with_a_directory_is_reported() {
        assert_eq!(
            collisions_of(paths(&["Foo", "foo/bar", "src/lib.rs"])),
            vec![paths(&["Foo", "foo"])]
        );
        assert_eq!(
            collisions_of(paths(&["README", "readme", "docs/a"])),
            vec![paths(&["README", "readme"])]
        );
        assert!(collisions_of(paths(&["a/b", "a/c", "b"])).is_empty());
        // APFS folds case fully: among others the long s is `s`, the Kelvin sign `k`.
        assert_eq!(
            collisions_of(paths(&["build.rs", "build.r\u{17f}"])),
            vec![paths(&["build.rs", "build.r\u{17f}"])]
        );
        assert_eq!(
            collisions_of(paths(&["Ma\u{212A}efile", "makefile"])),
            vec![paths(&["Ma\u{212A}efile", "makefile"])]
        );
    }
}
