//! Where config files live.

use std::collections::BTreeMap;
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
        Self {
            home: home.clone(),
            claude_dir: var("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            fusor_dir: var("FUSOR_HOME").unwrap_or_else(|| home.join(".fusor")),
            managed_dir: managed_dir(),
            cwd: cwd.to_path_buf(),
            project_root,
        }
    }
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
