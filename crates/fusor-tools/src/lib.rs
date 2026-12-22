//! The built-in tools: file reads and edits, search and shell.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use fusor_protocol::{BlobRef, ToolSpec};
use fusor_store::{LiveLock, SessionStore};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

mod apply_patch;
mod bash;
mod cap;
pub mod cgroup;
mod edit;
mod edits;
mod env;
pub mod envelope;
mod evidence;
mod glob;
mod grep;
pub mod guard;
pub mod patch;
mod preview;
mod process;
mod read;
mod read_stored;
pub mod reap;
mod registry;
mod replace;
pub mod review;
pub mod stored;
mod takeover;
pub mod task_env;
mod walk;
mod write;

pub(crate) use replace::replace_file;

pub use cap::{Captured, cap_output};
pub use edit::edit_strings;
pub use edits::{EditRecording, RecordedEdit};
pub use env::{child_env, is_secret_name};
pub use evidence::EvidenceBook;
pub use preview::{MAX_FILE_BYTES, file_before};
pub use process::{
    Exec, ExecOutcome, ExecSpec, LocalExec, ProcessGroups, kill_group, log_cut_note, poll_input,
};
pub use registry::ToolRegistry;
pub use stored::StoredBlobs;
pub use walk::IgnoreMatcher;

use envelope::Nonces;

/// The most characters one tool result holds by default (`output.capChars`).
pub(crate) const CAP_CHARS: usize = 30_000;

/// What every tool call can see and change.
pub struct ToolCtx {
    /// Set only for a live scout. Its registry and session use the same book.
    evidence: Option<Arc<EvidenceBook>>,
    scout_search: Option<Arc<fusor_policy::Policy>>,
    /// The working directory relative paths resolve against.
    pub cwd: Arc<Mutex<PathBuf>>,
    pub project_root: PathBuf,
    /// The checkout may itself use an alias such as macOS's /tmp. Compare
    /// direct edits relative to this one resolved spelling throughout the run.
    edit_root: Option<PathBuf>,
    pub store: Arc<SessionStore>,
    /// The session's live lock: tools write to the store through it and read through
    /// `lock.id()`.
    pub lock: Arc<LiveLock>,
    /// Canonical paths this session has read or written, which Write over an existing file
    /// and Edit require.
    pub(crate) read_files: Arc<Mutex<HashSet<PathBuf>>>,
    /// The modification time and length of each file in `read_files` when this session
    /// last read or wrote it, so Write and Edit refuse a file changed since.
    stamps: Arc<Mutex<HashMap<PathBuf, Stamp>>>,
    /// Direct writes in this request, used only if a review snapshot fails.
    edits: Option<EditRecording>,
    /// Armed for a single Bash call only while reviewing a lead request.
    bash_recording: Option<Box<review::BashRecording>>,
    pub cancel: CancellationToken,
    /// `ConfigPaths.home`: where the secret paths under home are.
    pub home: PathBuf,
    /// `ConfigPaths.fusor_dir`: where the trust file is.
    pub fusor_dir: PathBuf,
    /// The process groups of commands still running, killed at session end.
    pub groups: Arc<ProcessGroups>,
    /// The most characters a Bash result holds inline.
    pub cap_chars: usize,
    /// The blobs this session's tool results point to, which ReadStored may read.
    stored: Arc<StoredBlobs>,
    /// The session's nonces, which enveloping tools draw from (Ruling 59).
    nonces: Arc<Nonces>,
    /// The most bytes of one Bash result stored.
    store_limit: u64,
    /// The environment Bash's child environment is built from; `None` for the process
    /// environment, read at each call.
    parent_env: Option<Arc<BTreeMap<String, String>>>,
    /// The most time one Bash call may take: the step's remaining wall clock (Ruling 44).
    timeout_cap: Option<TimeoutCap>,
    /// Told the deadline each Bash call waits for (tests).
    deadline_probe: Option<DeadlineProbe>,
    /// The task's marker, installed in every Bash command of a sidekick (Ruling 73).
    task_mark: Option<Arc<reap::TaskMark>>,
    /// For a lead with a supervisor, the tasks root: a Bash command that runs there gets the
    /// sidekick's environment stripping (review D2). Its session sets it at each call.
    tasks_dir: Arc<Mutex<Option<PathBuf>>>,
    /// `sidekick.keepRemoteCredentials`, which that stripping honours as gate children's does.
    keep_remote: Arc<std::sync::atomic::AtomicBool>,
    /// Redacts Bash's output as it streams in, before its first write (Ruling S10).
    scanner: Option<Arc<fusor_secrets::Scanner>>,
    /// For a lead in a takeover, the task's `work/`: while one is set, reads from the tasks
    /// root arrive enveloped (Ruling S34). Its session sets it at each call.
    takeover_roots: Arc<Mutex<Vec<PathBuf>>>,
    /// The session's `.fusorignore` matcher: Glob and Grep never list or open what it lists.
    ignored: Option<Arc<dyn fusor_policy::IgnoredPaths>>,
}

/// Reads the step's remaining time at each Bash call; `None` for no cap.
pub type TimeoutCap = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

/// Receives the deadline a Bash call waits for (tests).
pub type DeadlineProbe = Arc<dyn Fn(std::time::Instant) + Send + Sync>;

impl ToolCtx {
    /// A context whose working directory starts at `project_root`, with nothing read yet.
    /// `home` and `fusor_dir` are the resolved `ConfigPaths.home` and
    /// `ConfigPaths.fusor_dir`. Bash's child environment is built from the process
    /// environment unless [`ToolCtx::with_parent_env`] gives another.
    pub fn new(
        project_root: PathBuf,
        home: PathBuf,
        fusor_dir: PathBuf,
        store: Arc<SessionStore>,
        lock: Arc<LiveLock>,
        cancel: CancellationToken,
    ) -> Self {
        // Canonical, so secrets match the canonical paths the tools resolve: on macOS
        // `/var/...` names `/private/var/...`.
        let canonical = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
        let (home, fusor_dir) = (canonical(home), canonical(fusor_dir));
        Self {
            evidence: None,
            scout_search: None,
            cwd: Arc::new(Mutex::new(project_root.clone())),
            edit_root: project_root.canonicalize().ok(),
            project_root,
            store,
            lock,
            read_files: Arc::new(Mutex::new(HashSet::new())),
            stamps: Arc::new(Mutex::new(HashMap::new())),
            edits: None,
            bash_recording: None,
            cancel,
            home,
            fusor_dir,
            groups: Arc::new(ProcessGroups::new()),
            cap_chars: CAP_CHARS,
            stored: Arc::new(StoredBlobs::default()),
            nonces: Arc::new(Nonces::default()),
            store_limit: cap::STORE_LIMIT,
            parent_env: None,
            timeout_cap: None,
            deadline_probe: None,
            task_mark: None,
            tasks_dir: Arc::new(Mutex::new(None)),
            keep_remote: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            scanner: None,
            takeover_roots: Arc::new(Mutex::new(Vec::new())),
            ignored: None,
        }
    }

    /// Attach the live scout's observation sink, if this registry has one.
    pub fn with_registry(mut self, tools: &ToolRegistry) -> Self {
        self.evidence = tools.evidence.clone();
        self
    }

    pub fn is_scout(&self) -> bool {
        self.evidence.is_some()
    }

    /// Glob and Grep skip every path `matcher` lists, and refuse a listed search root
    /// (Ruling S13). The session's one matcher, so a refresh reaches every reader.
    pub fn with_ignored(mut self, matcher: Arc<dyn fusor_policy::IgnoredPaths>) -> Self {
        self.ignored = Some(matcher);
        self
    }

    /// Sets the tasks root a lead's Bash checks its commands against (review D2); `None`
    /// for a sidekick, whose environment is already stripped, or a lead without delegation.
    pub fn set_tasks_dir(&self, dir: Option<PathBuf>) {
        *lock(&self.tasks_dir) = dir;
    }

    /// Sets whether a lead command in the tasks root keeps the remote credentials
    /// (`sidekick.keepRemoteCredentials`).
    pub fn set_keep_remote(&self, keep: bool) {
        self.keep_remote
            .store(keep, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn keep_remote(&self) -> bool {
        self.keep_remote.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The tasks root, if set.
    pub(crate) fn tasks_dir(&self) -> Option<PathBuf> {
        lock(&self.tasks_dir).clone()
    }

    /// Tracks command process groups in `groups`, such as the session's shared set.
    pub fn with_groups(mut self, groups: Arc<ProcessGroups>) -> Self {
        self.groups = groups;
        self
    }

    /// Stores at most `bytes` of one Bash result (64 MiB by default); a hook for tests.
    pub fn with_store_limit(mut self, bytes: u64) -> Self {
        self.store_limit = bytes;
        self
    }

    /// Builds Bash's child environment from `env` instead of the process environment.
    pub fn with_parent_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.parent_env = Some(Arc::new(env));
        self
    }

    /// Caps each Bash call's timeout to what `cap` returns at the call (Ruling 44). A cap of
    /// zero refuses the call.
    pub fn with_timeout_cap(mut self, cap: TimeoutCap) -> Self {
        self.timeout_cap = Some(cap);
        self
    }

    /// Tells `probe` the deadline each Bash call waits for, as the wait begins (tests).
    #[doc(hidden)]
    pub fn with_deadline_probe(mut self, probe: DeadlineProbe) -> Self {
        self.deadline_probe = Some(probe);
        self
    }

    /// Reports the deadline a Bash call is about to wait for to the probe, if any.
    pub(crate) fn report_deadline(&self, deadline: std::time::Instant) {
        if let Some(probe) = &self.deadline_probe {
            probe(deadline);
        }
    }

    /// Streams Bash's output through `scanner`'s redactor before it is held or spilled, so
    /// the spill file and the stored blob never hold a secret it knows (Ruling S10).
    pub fn with_scanner(mut self, scanner: Arc<fusor_secrets::Scanner>) -> Self {
        self.scanner = Some(scanner);
        self
    }

    /// The scanner Bash's output streams through, if any.
    pub(crate) fn scanner(&self) -> Option<&fusor_secrets::Scanner> {
        self.scanner.as_deref()
    }

    /// Installs `mark` on [`reap::MARK_FD`] in every Bash command, so everything a sidekick
    /// starts carries its task's descriptor mark (Ruling 73).
    pub fn with_task_mark(mut self, mark: Arc<reap::TaskMark>) -> Self {
        self.task_mark = Some(mark);
        self
    }

    /// The descriptor of the task's marker, if any.
    pub(crate) fn task_mark_fd(&self) -> Option<std::os::fd::RawFd> {
        self.task_mark.as_ref().map(|m| m.raw_fd())
    }

    /// The descriptor of the task's cgroup's `cgroup.procs`, if it has one (Ruling S26).
    pub(crate) fn task_cgroup_fd(&self) -> Option<std::os::fd::RawFd> {
        self.task_mark.as_ref().and_then(|m| m.cgroup_fd())
    }

    /// The cap on this Bash call's timeout, if any.
    pub(crate) fn timeout_cap(&self) -> Option<Duration> {
        self.timeout_cap.as_ref().and_then(|cap| cap())
    }

    /// The environment Bash's child environment is built from.
    pub(crate) fn parent_env(&self) -> BTreeMap<String, String> {
        match &self.parent_env {
            Some(env) => (**env).clone(),
            None => env::process_env(),
        }
    }

    /// Caps Bash results at `n` characters.
    pub fn with_cap_chars(mut self, n: usize) -> Self {
        self.cap_chars = n;
        self
    }

    /// The most characters a tool result holds inline (`output.capChars`).
    pub fn cap_chars(&self) -> usize {
        self.cap_chars
    }

    /// Reads and records stored blobs in `stored`, such as the set the session's supervisor
    /// registers labelled blobs in (Ruling 69).
    pub fn with_stored(mut self, stored: Arc<StoredBlobs>) -> Self {
        self.stored = stored;
        self
    }

    /// Draws envelope nonces from `nonces`, the lead session's shared set (Ruling 59).
    pub fn with_nonces(mut self, nonces: Arc<Nonces>) -> Self {
        self.nonces = nonces;
        self
    }

    /// The session's nonces.
    pub(crate) fn nonces(&self) -> &Nonces {
        &self.nonces
    }

    /// Records that a tool result in this session points to `r`, so ReadStored may read it.
    /// Callers of [`cap_output`] outside the tools record the pointers they return here.
    pub fn remember_blob(&self, r: &BlobRef) {
        self.stored.remember(r);
    }

    /// The blob a tool result in this session pointed to under `sha256`, and its source
    /// label if it holds untrusted text.
    pub(crate) fn stored_blob(&self, sha256: &str) -> Option<(BlobRef, Option<String>)> {
        self.stored.get(sha256)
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

    /// Whether this session has read or written the file at canonical path `canonical`.
    pub fn has_read(&self, canonical: &Path) -> bool {
        lock(&self.read_files).contains(canonical)
    }

    /// Records that this session has seen `canonical` as it is in `meta`.
    pub(crate) fn mark_read(&self, canonical: PathBuf, meta: &Metadata) {
        lock(&self.stamps).insert(canonical.clone(), Stamp::of(meta));
        lock(&self.read_files).insert(canonical);
    }

    /// `Ok` if `canonical` was read in this session and has not changed since.
    pub(crate) fn check_fresh(&self, canonical: &Path, meta: &Metadata) -> Result<(), String> {
        if !self.has_read(canonical) {
            return Err("the file exists; Read it before changing it".into());
        }
        if lock(&self.stamps).get(canonical) != Some(&Stamp::of(meta)) {
            return Err("the file changed since it was last read; Read it again".into());
        }
        Ok(())
    }

    /// Whether a search must not open or list `p`; see [`walk::is_secret`].
    pub(crate) fn is_secret(&self, p: &Path) -> bool {
        walk::is_secret(p, &self.home, &self.fusor_dir)
    }

    /// Whether the session's `.fusorignore` lists `p`.
    pub(crate) fn is_ignored(&self, p: &Path) -> bool {
        self.ignored.as_ref().is_some_and(|m| m.is_ignored(p))
    }

    /// Refresh the recursive search check from this call's effective policy.
    pub fn set_scout_search_policy(&mut self, policy: fusor_policy::Policy) {
        self.ignored = policy.ignored.clone();
        self.scout_search =
            (!policy.deny.is_empty() || !policy.ask.is_empty()).then(|| Arc::new(policy));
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
        if self.is_ignored(&p) || self.is_ignored(&root) {
            return Err(format!(
                "{}: a path listed in .fusorignore is never searched",
                p.display()
            ));
        }
        Ok(root)
    }
}

/// A file's modification time and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    fn of(meta: &Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        }
    }
}

/// The metadata of `p` (following links), or an error unless it is a regular file. Checked
/// before opening, so a FIFO or device is never opened and cannot block the tool.
pub(crate) fn regular_file(p: &Path) -> Result<Metadata, String> {
    let meta = std::fs::metadata(p).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    Ok(meta)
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
    /// The source label of the untrusted-data envelope `content` carries, if any. Such a
    /// result sizes itself under the cap and is never cut (Ruling 69).
    pub untrusted: Option<String>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            pointer: None,
            untrusted: None,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            pointer: None,
            untrusted: None,
        }
    }
}

/// A tool the lead model can call.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> ToolSpec;
    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput;

    /// The calls the policy judges in this call's place, each a tool name and input in that
    /// tool's form, or `None` to judge the call as it is (Ruling P7). The session acts on
    /// the strictest of their decisions. An empty list leaves nothing to judge, for an
    /// input the tool refuses anyway.
    fn canonical(&self, _input: &Value) -> Option<Vec<(&'static str, Value)>> {
        None
    }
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
