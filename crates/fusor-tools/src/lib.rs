//! The built-in tools: file reads and edits, search and shell.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use fusor_protocol::{BlobRef, ToolSpec};
use fusor_store::{LiveLock, SessionStore};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

mod edit;
mod glob;
mod grep;
mod read;
mod registry;
mod walk;
mod write;

pub use registry::ToolRegistry;

/// The most characters one tool result holds.
pub(crate) const CAP_CHARS: usize = 30_000;

/// What every tool call can see and change.
pub struct ToolCtx {
    /// The working directory relative paths resolve against.
    pub cwd: Arc<Mutex<PathBuf>>,
    pub project_root: PathBuf,
    pub store: Arc<SessionStore>,
    /// The session's live lock: tools write to the store through it and read through
    /// `lock.id()`.
    pub lock: Arc<LiveLock>,
    /// Canonical paths this session has read or written, which Write over an existing file
    /// and Edit require.
    pub read_files: Arc<Mutex<HashSet<PathBuf>>>,
    pub cancel: CancellationToken,
    /// `$HOME`, or `/`: where the secret paths under home are.
    pub home: PathBuf,
    /// `$FUSOR_HOME`, or `~/.fusor`: where the trust file is.
    pub fusor_dir: PathBuf,
}

impl ToolCtx {
    /// A context whose working directory starts at `project_root`, with nothing read yet.
    /// `home` and `fusor_dir` come from the process environment.
    pub fn new(
        project_root: PathBuf,
        store: Arc<SessionStore>,
        lock: Arc<LiveLock>,
        cancel: CancellationToken,
    ) -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let fusor_dir = var("FUSOR_HOME").unwrap_or_else(|| home.join(".fusor"));
        Self {
            cwd: Arc::new(Mutex::new(project_root.clone())),
            project_root,
            store,
            lock,
            read_files: Arc::new(Mutex::new(HashSet::new())),
            cancel,
            home,
            fusor_dir,
        }
    }

    /// `p` made absolute against the working directory.
    pub(crate) fn resolve(&self, p: &str) -> PathBuf {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            lock(&self.cwd).join(p)
        }
    }

    pub(crate) fn has_read(&self, canonical: &Path) -> bool {
        lock(&self.read_files).contains(canonical)
    }

    pub(crate) fn mark_read(&self, canonical: PathBuf) {
        lock(&self.read_files).insert(canonical);
    }

    /// Whether a search must not open or list `p`; see [`walk::is_secret`].
    pub(crate) fn is_secret(&self, p: &Path) -> bool {
        walk::is_secret(p, &self.home, &self.fusor_dir)
    }

    /// The canonical search root for an optional `path`, or an error message.
    pub(crate) fn search_root(&self, path: Option<&str>) -> Result<PathBuf, String> {
        let p = match path {
            Some(p) => self.resolve(p),
            None => lock(&self.cwd).clone(),
        };
        let root = std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if self.is_secret(&p) || self.is_secret(&root) {
            return Err(format!("{}: a secret path is never searched", p.display()));
        }
        Ok(root)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The result of one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    /// Where the full output is stored when `content` holds only part of it.
    pub pointer: Option<BlobRef>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            pointer: None,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            pointer: None,
        }
    }
}

/// A tool the lead model can call.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> ToolSpec;
    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput;
}

/// `input` deserialized as `T`, or an error result carrying serde's message.
pub(crate) fn parse<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input)
        .map_err(|e| ToolOutput::error(format!("{tool}: invalid input: {e}")))
}

/// `s` cut to at most `max` characters, at a character boundary.
pub(crate) fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}
