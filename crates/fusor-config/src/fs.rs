//! Read-only filesystem access for config loading, with the stored-credential guard.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// Other tools' stored login credentials, which Fusor never reads. Each entry is a path
/// suffix matched against a path's trailing components, ignoring ASCII case so that a
/// case-insensitive filesystem cannot slip a variant past it. `.credentials.json` is
/// Claude Code's (under `~/.claude` or `$CLAUDE_CONFIG_DIR`); `.codex/auth.json` is
/// Codex's. `StdFs` also refuses `$CODEX_HOME/auth.json`.
pub const NEVER_READ: &[&str] = &[".credentials.json", ".codex/auth.json"];

/// The filesystem operations config loading needs. Nothing here writes.
pub trait ReadFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>>;
    fn exists(&self, p: &Path) -> bool;
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>>;
    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf>;
    /// Whether `p` is a directory, following links.
    fn is_dir(&self, p: &Path) -> bool {
        self.read_dir(p).is_ok()
    }
}

/// The real filesystem. `read` refuses every `NEVER_READ` path, before and after
/// resolving symlinks, so no caller can read one by mistake.
#[derive(Debug, Clone)]
pub struct StdFs {
    /// Exact refused files beyond the `NEVER_READ` suffixes: `$CODEX_HOME/auth.json`.
    refused: Vec<PathBuf>,
}

impl StdFs {
    /// `env` supplies `CODEX_HOME`, which moves Codex's `auth.json`.
    pub fn new(env: &BTreeMap<String, String>) -> Self {
        let refused = env
            .get("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(|home| Path::new(home).join("auth.json"))
            .into_iter()
            .collect();
        Self { refused }
    }

    fn is_refused(&self, p: &Path) -> bool {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_ascii_lowercase());
        let p = lower(p);
        NEVER_READ.iter().any(|suffix| p.ends_with(suffix))
            || self.refused.iter().any(|r| lower(r) == p)
    }
}

impl ReadFs for StdFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        let resolved = std::fs::canonicalize(p);
        let refused = self.is_refused(p)
            || resolved.as_deref().is_ok_and(|r| self.is_refused(r))
            || self
                .refused
                .iter()
                .filter_map(|r| std::fs::canonicalize(r).ok())
                .any(|r| resolved.as_deref().is_ok_and(|p| p == r));
        if refused {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} holds stored login credentials, which Fusor never reads",
                    p.display()
                ),
            ));
        }
        std::fs::read(p)
    }

    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(p)?
            .map(|entry| entry.map(|e| e.path()))
            .collect()
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        p.is_dir()
    }
}

/// Wraps another `ReadFs` and logs every path passed to it, for tests that check what
/// a load touched.
#[cfg(any(test, feature = "test-util"))]
pub struct RecordingFs {
    inner: Box<dyn ReadFs>,
    touched: std::sync::Mutex<Vec<PathBuf>>,
}

#[cfg(any(test, feature = "test-util"))]
impl RecordingFs {
    pub fn new(inner: impl ReadFs + 'static) -> Self {
        Self {
            inner: Box::new(inner),
            touched: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Every path touched so far, in order.
    pub fn touched(&self) -> Vec<PathBuf> {
        self.touched.lock().unwrap().clone()
    }

    fn log(&self, p: &Path) {
        self.touched.lock().unwrap().push(p.to_path_buf());
    }
}

#[cfg(any(test, feature = "test-util"))]
impl ReadFs for RecordingFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.log(p);
        self.inner.read(p)
    }

    fn exists(&self, p: &Path) -> bool {
        self.log(p);
        self.inner.exists(p)
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.log(p);
        self.inner.read_dir(p)
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.log(p);
        self.inner.canonicalize(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.log(p);
        self.inner.is_dir(p)
    }
}
