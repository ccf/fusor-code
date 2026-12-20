//! Where config files live.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::fs::ReadFs;

/// The directories settings are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    /// `$HOME`, or `/`. What `~/` means in instruction-file imports.
    pub home: PathBuf,
    /// `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub claude_dir: PathBuf,
    /// `$FUSOR_HOME`, or `~/.fusor`.
    pub fusor_dir: PathBuf,
    /// The OS managed-settings directory; `None` on other platforms.
    pub managed_dir: Option<PathBuf>,
    pub cwd: PathBuf,
    /// The nearest ancestor of `cwd` containing `.git`, or `cwd` itself.
    pub project_root: PathBuf,
    /// The tasks root (Ruling 41): `$FUSOR_TASKS_DIR`, else `$XDG_STATE_HOME/fusor/tasks`,
    /// else `~/.local/state/fusor/tasks`; never under `fusor_dir`. A relative value of
    /// either variable is ignored. As written: [`ConfigPaths::check_tasks_dir`] gives the
    /// canonical path every task path must be built from.
    pub tasks_dir: PathBuf,
}

impl ConfigPaths {
    /// Resolves the paths from `env` (not the process environment). Without `HOME`, the
    /// home-relative defaults fall back to `/`.
    pub fn from_env(env: &BTreeMap<String, String>, cwd: &Path, fs: &dyn ReadFs) -> Self {
        let var = |name: &str| env.get(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = var("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let project_root = cwd
            .ancestors()
            .find(|dir| fs.exists(&dir.join(".git")))
            .unwrap_or(cwd)
            .to_path_buf();
        let absolute = |name: &str| var(name).filter(|p| p.is_absolute());
        let tasks_dir = absolute("FUSOR_TASKS_DIR").unwrap_or_else(|| {
            absolute("XDG_STATE_HOME")
                .unwrap_or_else(|| home.join(".local/state"))
                .join("fusor/tasks")
        });
        Self {
            home: home.clone(),
            claude_dir: var("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            fusor_dir: var("FUSOR_HOME").unwrap_or_else(|| home.join(".fusor")),
            managed_dir: managed_dir(),
            cwd: cwd.to_path_buf(),
            project_root,
            tasks_dir,
        }
    }

    /// Check the proposed location without creating directories. A private task must
    /// still recheck after creation, when the entire path can be resolved.
    pub fn preview_tasks_dir(&self, user_repo: &Path) -> Result<PathBuf, TasksDirError> {
        self.check_overlap(canonical_prefix(&self.tasks_dir), user_repo)
    }

    /// Creates the tasks root (mode 0700 for every directory it creates) and returns its
    /// canonical path, for `TasksRoot::open`. Refuses a root that lies inside, or contains,
    /// `fusor_dir`, `claude_dir` or `user_repo`, each of which would deny or capture the
    /// task directories (Ruling 76). Paths are compared canonical, so a link or macOS's
    /// `/tmp` and `/var` aliases cannot hide an overlap: the root after creating it, the
    /// others by their longest existing prefix. Names are also compared case-folded, which
    /// can only refuse more.
    pub fn check_tasks_dir(&self, user_repo: &Path) -> Result<PathBuf, TasksDirError> {
        self.preview_tasks_dir(user_repo)?;
        let create = |source| TasksDirError::Create {
            path: self.tasks_dir.clone(),
            source,
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.tasks_dir)
            .map_err(create)?;
        let root = std::fs::canonicalize(&self.tasks_dir).map_err(create)?;
        self.check_overlap(root, user_repo)
    }

    fn check_overlap(&self, root: PathBuf, user_repo: &Path) -> Result<PathBuf, TasksDirError> {
        let others = [
            ("the Fusor directory", &self.fusor_dir),
            ("the Claude config directory", &self.claude_dir),
            ("the repository", &user_repo.to_path_buf()),
        ];
        for (what, other) in others {
            let canonical = canonical_prefix(other);
            let (a, b) = (folded(&root), folded(&canonical));
            if a.starts_with(&b) || b.starts_with(&a) {
                return Err(TasksDirError::Overlap {
                    tasks_dir: root,
                    what,
                    other: canonical,
                });
            }
        }
        Ok(root)
    }
}

/// Why the tasks root cannot be used.
#[derive(Debug)]
pub enum TasksDirError {
    /// It could not be created or resolved.
    Create { path: PathBuf, source: io::Error },
    /// It lies inside, or contains, `other` (canonical).
    Overlap {
        tasks_dir: PathBuf,
        what: &'static str,
        other: PathBuf,
    },
}

impl fmt::Display for TasksDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create { path, source } => write!(
                f,
                "the tasks root {} cannot be created: {source}; set FUSOR_TASKS_DIR to a usable directory",
                path.display()
            ),
            Self::Overlap {
                tasks_dir,
                what,
                other,
            } => write!(
                f,
                "the tasks root {} overlaps {what} {}; set FUSOR_TASKS_DIR to a directory outside both",
                tasks_dir.display(),
                other.display()
            ),
        }
    }
}

impl std::error::Error for TasksDirError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Create { source, .. } => Some(source),
            Self::Overlap { .. } => None,
        }
    }
}

/// `p` with its longest existing prefix canonicalised and the rest appended as written
/// (`.` and `..` in the rest resolved lexically).
fn canonical_prefix(p: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(mut out) = std::fs::canonicalize(&cur) {
            for c in rest.iter().rev() {
                if c == ".." {
                    out.pop();
                } else if c != "." {
                    out.push(c);
                }
            }
            return out;
        }
        let Some(name) = cur.file_name().map(|n| n.to_owned()).or_else(|| {
            cur.components()
                .next_back()
                .map(|c| c.as_os_str().to_owned())
        }) else {
            return p.to_path_buf();
        };
        rest.push(name);
        if !cur.pop() {
            return p.to_path_buf();
        }
    }
}

fn folded(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

fn managed_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(PathBuf::from("/Library/Application Support/ClaudeCode"))
    } else if cfg!(target_os = "linux") {
        Some(PathBuf::from("/etc/claude-code"))
    } else {
        None
    }
}
