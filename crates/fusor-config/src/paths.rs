//! Where config files live.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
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

    /// The project, Fusor home and tasks root for a trusted folder snapshot. Resolves
    /// aliases without creating anything. Use the returned paths for creation and
    /// repeat the check afterwards, before writing any history.
    pub fn snapshot_dirs(&self) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let resolve = |what: &str, path: &Path, read: fn(&Path) -> io::Result<PathBuf>| {
            read(path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot resolve {what} {}: {e}", path.display()),
                )
            })
        };
        let project = resolve("project folder", &self.project_root, canonical_directory)?;
        let home = resolve("home directory", &self.home, directory_prefix)?;
        if crate::trust::too_broad(&project, &home) || contains_alias(&project, &home)? {
            return Err(io::Error::other(format!(
                "refusing to snapshot {}: the root, home or an ancestor of home",
                project.display()
            )));
        }
        let storage = resolve("Fusor storage", &self.fusor_dir, directory_prefix)?;
        let tasks = resolve("tasks directory", &self.tasks_dir, directory_prefix)?;
        let claude = resolve(
            "Claude config directory",
            &self.claude_dir,
            directory_prefix,
        )?;
        for (a, b) in [
            (&project, &storage),
            (&project, &tasks),
            (&storage, &tasks),
            (&claude, &tasks),
        ] {
            if contains_alias(a, b)? || contains_alias(b, a)? {
                return Err(io::Error::other(format!(
                    "cannot prepare a snapshot because {} overlaps {}",
                    a.display(),
                    b.display()
                )));
            }
        }
        Ok((project, storage, tasks))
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

/// Only a genuinely missing suffix of ordinary names may be appended. A dangling
/// link, inaccessible prefix or unresolved `..` could hide an overlap.
fn directory_prefix(path: &Path) -> io::Result<PathBuf> {
    // Strip trailing slashes so lstat sees a final link, even a dangling one.
    let path: PathBuf = std::path::absolute(path)?.components().collect();
    let mut prefix = path.as_path();
    loop {
        match prefix.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound && prefix.file_name().is_some() => {
                prefix = prefix.parent().ok_or(e)?;
            }
            Err(e) => return Err(e),
            Ok(_) => break,
        }
    }
    let mut dir = canonical_directory(prefix)?;
    if prefix != path {
        dir.push(path.strip_prefix(prefix).map_err(io::Error::other)?);
    }
    Ok(dir)
}

fn canonical_directory(path: &Path) -> io::Result<PathBuf> {
    let dir = path.canonicalize()?;
    if !dir.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(dir)
}

/// Canonical names catch links. Also check the directory itself against existing
/// ancestors, as a bind mount can give one directory two canonical names.
fn contains_alias(dir: &Path, path: &Path) -> io::Result<bool> {
    if folded(path).starts_with(folded(dir)) {
        return Ok(true);
    }
    let identity = |p: &Path| match p.metadata() {
        Ok(meta) => Ok(Some((meta.dev(), meta.ino()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("cannot inspect directory {}: {e}", p.display()),
        )),
    };
    if let Some(id) = identity(dir)? {
        for ancestor in path.ancestors() {
            if identity(ancestor)? == Some(id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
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
