//! The user's repo, read only through [`UserGit`] plumbing that loads no work tree.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use fusor_protocol::journal::BranchState;
use fusor_protocol::task::GitSha;
use sha2::{Digest, Sha256};

use crate::runner::{GitError, UserEnv, UserGit};

/// The ignore sources a capture or snapshot walk applies on top of each directory's
/// `.gitignore`. [`UserRepo::ignore_sources`] fills the user repo's; callers push more (a task
/// capture adds the harness repo's `info/exclude`, a snapshot the landing stage pattern).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreSources {
    pub info_exclude: Vec<PathBuf>,
    pub excludes_file: Option<PathBuf>,
    pub ignorecase: bool,
    pub extra: Vec<String>,
}

/// Rule 4's command-valued settings, as `git config --get-regexp` patterns.
const PROGRAM_SETTINGS: &str = r"^(core\.hookspath|core\.fsmonitor|filter\..*\.(clean|smudge|process)|diff\..*\.textconv|diff\.external|merge\..*\.driver)$";

/// Known hook managers, flagged whether or not the base has them, since a result may add one.
const HOOK_MANAGERS: [&str; 3] = [".husky", "lefthook.yml", ".pre-commit-config.yaml"];

/// The attributes that make git convert content between the index and the work tree (Ruling 48).
const CONVERSION_ATTRS: [&str; 5] = ["filter", "text", "eol", "ident", "working-tree-encoding"];

/// The user's repo: its work tree root and a [`UserGit`] on its git dir.
#[derive(Debug, Clone)]
pub struct UserRepo {
    root: PathBuf,
    git: UserGit,
    common_dir: PathBuf,
}

impl UserRepo {
    /// Finds the repo holding `project_root`, with the process's `HOME`, `XDG_CONFIG_HOME` and
    /// system config, and refuses the repos in Ruling 40.
    pub fn discover(project_root: &Path) -> Result<UserRepo, GitError> {
        Self::discover_in(project_root, UserEnv::from_process())
    }

    /// [`UserRepo::discover`] with an explicit environment, for tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn discover_with(project_root: &Path, env: UserEnv) -> Result<UserRepo, GitError> {
        Self::discover_in(project_root, env)
    }

    fn discover_in(project_root: &Path, env: UserEnv) -> Result<UserRepo, GitError> {
        let out = UserGit::discovery(
            &env,
            project_root,
            &[
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
                "--show-toplevel",
            ],
        )
        .map_err(|e| {
            GitError::Refused(format!(
                "{} is not inside a git work tree: {e}",
                project_root.display()
            ))
        })?;
        let lines: Vec<&str> = out.lines().collect();
        let [git_dir, common_dir, root] = lines[..] else {
            return Err(GitError::Refused(format!(
                "{} is not inside a git work tree",
                project_root.display()
            )));
        };
        let repo = UserRepo {
            root: Path::new(root).canonicalize()?,
            git: UserGit::new(Path::new(git_dir).canonicalize()?, env),
            common_dir: Path::new(common_dir).canonicalize()?,
        };
        repo.refuse_unsupported()?;
        Ok(repo)
    }

    /// Ruling 40: partial clones, sparse checkouts and `core.autocrlf=true` are refused until
    /// tested.
    fn refuse_unsupported(&self) -> Result<(), GitError> {
        let refuse = |what: &str| {
            Err(GitError::Refused(format!(
                "delegation does not support {what} yet ({})",
                self.root.display()
            )))
        };
        let promisor = self
            .git
            .config_get_regexp(r"^remote\..*\.promisor$")?
            .iter()
            .any(|(_, _, v)| truthy(v));
        if self
            .git
            .config_get("extensions.partialClone", None)?
            .is_some()
            || promisor
        {
            return refuse("a partial clone");
        }
        if self
            .git
            .config_get("core.sparseCheckout", None)?
            .is_some_and(|v| truthy(&v))
        {
            return refuse("a sparse checkout");
        }
        if self
            .git
            .config_get("core.autocrlf", None)?
            .is_some_and(|v| truthy(&v))
        {
            return refuse("core.autocrlf=true");
        }
        Ok(())
    }

    /// The work tree root (`--show-toplevel`), canonical.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn git(&self) -> &UserGit {
        &self.git
    }

    /// The canonical `--git-common-dir`, shared by every linked worktree of the repo.
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }

    /// The harness repo and landing lock key: the first 16 hex characters of the SHA-256 of
    /// the canonical `--git-common-dir` (Rulings 32 and 91).
    pub fn repo_hash(&self) -> String {
        short_hash(&self.common_dir)
    }

    /// The key for this work tree's `HEAD` in the harness repo: the same hash over the work
    /// tree's canonical path (Ruling 91).
    pub fn worktree_hash(&self) -> String {
        short_hash(&self.root)
    }

    /// The checked-out branch's symbolic ref, or the detached `HEAD`'s commit.
    pub fn branch(&self) -> Result<BranchState, GitError> {
        match self.git.symbolic_head()? {
            Some(r) => Ok(BranchState::Branch(r)),
            None => Ok(BranchState::Detached(self.head()?)),
        }
    }

    /// The commit at `HEAD`.
    pub fn head(&self) -> Result<GitSha, GitError> {
        let out = self.git.rev_parse(&["--verify", "HEAD^{commit}"])?;
        GitSha::parse(&out).map_err(|_| GitError::Output {
            argv: vec!["rev-parse".into(), "HEAD".into()],
            detail: out,
        })
    }

    /// The user's ignore sources: `info/exclude`, `core.excludesFile` (or git's default,
    /// `$XDG_CONFIG_HOME/git/ignore` or `~/.config/git/ignore`, when unset) and
    /// `core.ignorecase`, with `extra` empty. A setting that cannot be read counts as unset.
    pub fn ignore_sources(&self) -> IgnoreSources {
        let excludes_file = match self.git.config_get("core.excludesFile", Some("path")) {
            Ok(Some(v)) => Some(self.root.join(v)),
            _ => self.default_excludes_file(),
        };
        let ignorecase = matches!(
            self.git.config_get("core.ignorecase", Some("bool")),
            Ok(Some(v)) if v == "true"
        );
        IgnoreSources {
            info_exclude: vec![self.common_dir.join("info").join("exclude")],
            excludes_file,
            ignorecase,
            extra: Vec::new(),
        }
    }

    fn default_excludes_file(&self) -> Option<PathBuf> {
        let base = match self.git.env().xdg_config_home() {
            Some(x) => x.to_path_buf(),
            None => self.git.env().home()?.join(".config"),
        };
        Some(base.join("git").join("ignore")).filter(|p| p.is_file())
    }

    /// Rule 4: the in-tree program paths of every command-valued git setting in effect for the
    /// repo (system, global and repo config), plus the known hook managers. Paths are relative
    /// to the root; a value that resolves outside the work tree, or names a program found on
    /// `PATH`, is left out, because no merge can change it.
    pub fn program_paths(&self) -> Result<Vec<(String, PathBuf)>, GitError> {
        let mut found = BTreeSet::new();
        for (_, key, value) in self.git.config_get_regexp(PROGRAM_SETTINGS)? {
            let path = if key == "core.hookspath" {
                Some(value.as_str())
            } else if key == "core.fsmonitor" && (truthy(&value) || falsy(&value)) {
                None
            } else {
                program_of(&value)
            };
            if let Some(rel) = path.and_then(|p| self.in_tree(p)) {
                found.insert((key, rel));
            }
        }
        for m in HOOK_MANAGERS {
            found.insert(("hook manager".to_owned(), PathBuf::from(m)));
        }
        Ok(found.into_iter().collect())
    }

    /// Resolves a setting's path against the work tree root (expanding `~/`) and returns it
    /// relative to the root, or `None` if it lies outside.
    fn in_tree(&self, value: &str) -> Option<PathBuf> {
        let expanded = match value.strip_prefix("~/") {
            Some(rest) => self.git.env().home()?.join(rest),
            None => PathBuf::from(value),
        };
        let abs = normalize(&self.root.join(expanded));
        // An existing path is compared canonically, so a link or `/tmp` alias cannot hide it.
        let abs = abs.canonicalize().unwrap_or(abs);
        let rel = abs.strip_prefix(&self.root).ok()?;
        (!rel.as_os_str().is_empty()).then(|| rel.to_path_buf())
    }

    /// Ruling 48: of `paths`, those whose attributes at `HEAD` (and in `info/attributes`) make
    /// git convert content (a `filter`, `ident` or `working-tree-encoding`, or `eol=crlf`),
    /// each with the attributes that did, such as `filter=lfs`.
    pub fn conversion_attrs(
        &self,
        paths: &[PathBuf],
    ) -> Result<BTreeMap<PathBuf, String>, GitError> {
        let mut found: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        for (path, attr, value) in self.git.check_attr(&CONVERSION_ATTRS, paths)? {
            let converts = match attr.as_str() {
                "eol" => value == "crlf",
                "text" => false,
                _ => value != "unspecified" && value != "unset",
            };
            if converts {
                found
                    .entry(path)
                    .or_default()
                    .push(format!("{attr}={value}"));
            }
        }
        Ok(found.into_iter().map(|(p, v)| (p, v.join(" "))).collect())
    }
}

fn short_hash(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(path.as_os_str().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

fn truthy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "1" | ""
    )
}

fn falsy(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    )
}

/// The program a shell command runs: its first word, unquoted, if it names a path (holds a
/// `/` or starts with `~/`). A bare name is looked up on `PATH`, so it is not in the tree.
fn program_of(command: &str) -> Option<&str> {
    let command = command.trim_start();
    let word = match command.chars().next()? {
        q @ ('"' | '\'') => command[1..].split(q).next()?,
        _ => command.split_whitespace().next()?,
    };
    word.contains('/').then_some(word)
}

/// Removes `.` and resolves `..` lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}
