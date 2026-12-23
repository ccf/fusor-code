//! The lead's local review inputs. The unit of work is a person's request,
//! independent of model turns, compaction, task delivery and the live branch.
//! Never log these raw inputs or pass them directly to a model.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fusor_config::{ConfigPaths, TrustState};
use fusor_git::snapshot::{LiveSnapshot, SnapshotChanges, SnapshotSource};
use fusor_git::{Caps, CaptureError, HarnessRepo};
use fusor_policy::Policy;
pub use fusor_protocol::critic::LandingMark;
use fusor_protocol::critic::{Ran, Work};
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, GitSha};
use fusor_protocol::{BlobRef, ContentBlock, LogEvent};
use fusor_secrets::Scanner;
use fusor_store::{LiveLock, LogRecord, SessionStore};
use fusor_tools::review::RecordedCommand;
use fusor_tools::{EditRecording, RecordedEdit, ToolCtx};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::Inbox;
use crate::critic::{Command, Gaps, Observations};

pub const REQUEST_LABEL: &str = "These files changed during the request. Some changes may be the user’s. Check the goal before attributing a change to the lead.";
pub const FALLBACK: &str =
    "Snapshot unavailable. Review covers recorded file edits only. Command changes may be missing.";
pub const RESUMED_FALLBACK: &str = "Snapshot unavailable. Review covers recorded file edits only. Command changes may be missing. Edits made before this resume are not covered.";

/// Begins the id of an invocation that the person typed, and of each command in it.
pub(crate) const TYPED_PREFIX: &str = "chat-";

fn fallback(resumed: bool) -> &'static str {
    if resumed { RESUMED_FALLBACK } else { FALLBACK }
}

/// A failed walk provides no reliable count of changed files. Preserve the
/// cause without retaining paths or error text from Git.
#[derive(Clone, Copy)]
pub enum CaptureLimit {
    Entries,
    Bytes,
    Flags,
}

impl CaptureLimit {
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Entries => "Snapshot capture reached its entry limit.",
            Self::Bytes => "Snapshot capture reached its byte limit.",
            Self::Flags => "Snapshot capture reached its flag limit.",
        }
    }
}

fn take(
    source: &mut SnapshotSource,
    cancel: &CancellationToken,
) -> Result<LiveSnapshot, Option<CaptureLimit>> {
    source
        .take(Caps::default(), |_| !cancel.is_cancelled())
        .map_err(|error| match error {
            CaptureError::EntryCap { .. } => Some(CaptureLimit::Entries),
            CaptureError::TotalCap { .. } => Some(CaptureLimit::Bytes),
            CaptureError::TooManyFlags { .. } => Some(CaptureLimit::Flags),
            _ => None,
        })
}

/// Borrowed while the references are pinned. A recorded edit cannot fill a
/// hole in a successful snapshot comparison, which may have excluded that path.
#[derive(Clone, Copy)]
pub enum Revision<'a> {
    /// The task's own checkout policy adds restrictions to the current lead policy.
    Task {
        repo: &'a HarnessRepo,
        base: &'a GitSha,
        head: &'a GitSha,
        base_flags: &'a [Flag],
        head_flags: &'a [Flag],
        policy: &'a Policy,
    },
    Snapshots {
        repo: &'a HarnessRepo,
        before: &'a LiveSnapshot,
        after: &'a LiveSnapshot,
        delta: &'a SnapshotChanges,
    },
    Recorded {
        /// Raw local writes. Omitted paths can still have bytes for copy checks.
        edits: &'a BTreeMap<PathBuf, RecordedEdit>,
        omitted: &'a [PathBuf],
        limit: Option<CaptureLimit>,
        /// The in-memory recording starts over on resume.
        resumed: bool,
    },
}

impl Revision<'_> {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Snapshots { .. } => REQUEST_LABEL,
            Self::Task { .. } => "Changes from the task base to the captured head.",
            Self::Recorded { resumed, .. } => fallback(*resumed),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Proposal<'a> {
    pub work: Work,
    pub goal: &'a str,
    pub revision: Revision<'a>,
    /// A subset of the snapshot diff. Exclude only after the builder has
    /// checked both versions and any copies for withheld content.
    pub(crate) landed: &'a BTreeSet<PathBuf>,
    pub(crate) gaps: Gaps,
    /// Ordered local records, checked against the current files by Review.
    pub commands: &'a [Command<'a>],
    /// Current lead policy including session overrides as of this answer.
    pub policy: &'a Policy,
    pub scanner: &'a Scanner,
}

/// An accepted merge and the exact changes it wrote, in landing order.
/// Paths and object IDs stay local, including on a partial landing.
pub struct ReviewedLanding {
    pub base: GitSha,
    pub head: GitSha,
    pub written: Vec<FileChange>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Checkpoint {
    landed_through: LandingMark,
    snapshot: String,
}

/// As in landed_sync, the result of merging local edits into a file is
/// not the task's version. Require *both* sides of each actual write to
/// match the approved patch, and a continuous chain from request start
/// to proposal. A gap, a direct write or a failed comparison keeps it in.
fn explained_by_landings(
    repo: &HarnessRepo,
    delta: &SnapshotChanges,
    recording: &EditRecording,
    landings: Vec<ReviewedLanding>,
    cancel: &CancellationToken,
) -> BTreeSet<PathBuf> {
    if landings.is_empty() || delta.changes.is_empty() {
        return BTreeSet::new();
    }
    let mut expected: BTreeMap<_, _> = delta
        .changes
        .iter()
        .map(|c| (&c.path, c.before.clone()))
        .collect();
    for path in recording
        .recorded_edits()
        .keys()
        .chain(&recording.omitted_edits())
    {
        expected.remove(path);
    }
    for landing in landings {
        if cancel.is_cancelled() || expected.is_empty() {
            return BTreeSet::new();
        }
        let Ok(changes) = fusor_git::diff::changes(repo, &landing.base, &landing.head) else {
            return BTreeSet::new();
        };
        let patch: BTreeMap<_, _> = changes.iter().map(|c| (&c.path, c)).collect();
        for write in landing.written {
            let Some(prior) = expected.get_mut(&write.path) else {
                continue;
            };
            if *prior == write.before && patch.get(&write.path).copied() == Some(&write) {
                *prior = write.after;
            } else {
                expected.remove(&write.path);
            }
        }
    }
    delta
        .changes
        .iter()
        .filter(|c| expected.get(&c.path) == Some(&c.after))
        .map(|c| c.path.clone())
        .collect()
}

type Prepare = Arc<dyn Fn(Proposal<'_>) + Send + Sync>;

/// Stop waiting even if a worker is inside a blocking Git operation. Its
/// next progress check stops the walk and Drop releases any late pins.
async fn bounded<T>(
    work: CancellationToken,
    deadline: Instant,
    job: impl Future<Output = T>,
) -> Option<T> {
    let _guard = work.clone().drop_guard();
    tokio::select! {
        biased;
        _ = work.cancelled() => None,
        _ = tokio::time::sleep_until(deadline) => None,
        result = job => (Instant::now() < deadline).then_some(result),
    }
}

pub(crate) fn deadline(seconds: u64) -> Instant {
    let now = Instant::now();
    now.checked_add(std::time::Duration::from_secs(seconds))
        .unwrap_or_else(|| now + std::time::Duration::from_secs(u32::MAX.into()))
}

/// Rebuild the goal from the original typed blocks, even if compaction
/// removed them from the live conversation.
pub(crate) struct Recovery {
    pub(crate) work: Work,
    pub(crate) observations: Observations,
    goal: String,
    baseline: Option<GitSha>,
    checkpoint: Option<BlobRef>,
    /// Where the commands of a typed skill can begin. They run before their message is
    /// logged.
    typed_from: u64,
}

impl Recovery {
    /// Whether the call `id`, logged as `seq`, belongs to this request.
    pub(crate) fn covers(&self, seq: u64, id: &str) -> bool {
        let Work::Request { seq: first, .. } = self.work else {
            return false;
        };
        seq >= first || seq >= self.typed_from && id.starts_with(TYPED_PREFIX)
    }

    pub(crate) fn from_log(log: &[LogRecord]) -> Option<Self> {
        let event = log.iter().rev().find(|r| {
            matches!(
                r.event,
                LogEvent::CriticStarted {
                    work: Work::Request { .. },
                    ..
                } | LogEvent::CriticSkipped {
                    work: Work::Request { .. },
                    ..
                } | LogEvent::SessionEnded { .. }
            )
        })?;
        let LogEvent::CriticStarted {
            work: work @ Work::Request { seq, block },
            baseline,
            checkpoint,
            ..
        } = &event.event
        else {
            return None;
        };
        // The last request ended with an answer, and its own typed commands came before that.
        let earlier = log.iter().rev().filter(|r| r.seq < *seq);
        let typed_from = earlier
            .take_while(|r| {
                !matches!(
                    r.event,
                    LogEvent::ModelTurn { .. } | LogEvent::SessionResumed { .. }
                )
            })
            .last()
            .map_or(*seq, |r| r.seq);
        let mut goal = Vec::new();
        for entry in log.iter().filter(|r| r.seq >= *seq) {
            if let LogEvent::HistoryMessage {
                typed: Some(typed),
                message,
                ..
            } = &entry.event
            {
                for &index in typed {
                    if goal.is_empty() && (entry.seq != *seq || index != *block) {
                        return None;
                    }
                    if let Some(ContentBlock::Text { text, .. }) = message.content.get(index) {
                        goal.push(text.as_str());
                    }
                }
            }
        }
        Some(Self {
            work: *work,
            goal: goal.join("\n"),
            observations: Observations::default(),
            baseline: baseline.clone(),
            checkpoint: checkpoint.clone(),
            typed_from,
        })
    }
}

pub(crate) struct Tracker {
    recovery: Option<Recovery>,
    history: Box<History>,
    work: Option<Work>,
    goal: String,
    warned: bool,
    resumed: bool,
    landed_through: Option<LandingMark>,
}

/// The same source sees every walk, including any validated rules from a
/// worker that has not yet returned. Never wait for that worker on the
/// async thread or start a competing walk with an empty rule set.
struct SessionSource {
    paths: ConfigPaths,
    trust: TrustState,
    session: String,
    scanner: Arc<Scanner>,
    state: Mutex<Source>,
}

enum Source {
    New,
    Open(Box<SnapshotSource>),
    // A failed restore cannot establish which exclusions were in force.
    Unavailable,
}

impl SessionSource {
    fn open(&self) -> Option<Box<SnapshotSource>> {
        SnapshotSource::new(&self.paths, self.trust, &self.session, &self.scanner)
            .ok()
            .map(Box::new)
    }
}

/// Pins belong to the worker that took them. The repository handle keeps
/// their cleanup independent of any subsequent walk using the same source.
struct History {
    source: Arc<SessionSource>,
    repo: Option<Arc<HarnessRepo>>,
    before: Result<LiveSnapshot, Option<CaptureLimit>>,
    answers: Vec<String>,
    observations: Observations,
    prepare: Option<Prepare>,
}

impl History {
    fn new(source: Arc<SessionSource>, prepare: Option<Prepare>) -> Self {
        Self {
            source,
            repo: None,
            before: Err(None),
            answers: Vec::new(),
            observations: Observations::default(),
            prepare,
        }
    }

    fn release(&mut self) {
        self.observations = Observations::default();
        let before = std::mem::replace(&mut self.before, Err(None));
        if let Some(repo) = self.repo.take() {
            for pin in self
                .answers
                .drain(..)
                .chain(before.ok().map(|b| b.reference))
            {
                if repo.unpin(&pin).is_err() {
                    tracing::warn!("could not release a private review snapshot");
                }
            }
        }
    }

    fn start(&mut self, cancel: &CancellationToken) {
        self.release();
        let Ok(mut state) = self.source.state.try_lock() else {
            return;
        };
        if matches!(*state, Source::New)
            && let Some(source) = self.source.open()
        {
            *state = Source::Open(source);
        }
        if let Source::Open(source) = &mut *state {
            self.before = take(source, cancel);
            self.repo = source.shared_repo();
        }
    }

    fn restore(&mut self, saved: Option<Vec<u8>>, baseline: Option<GitSha>) {
        let Ok(mut state) = self.source.state.try_lock() else {
            return;
        };
        let Some(saved) = saved else { return };
        let Some(mut source) = self.source.open() else {
            return;
        };
        if let Ok(before) = source.restore(&saved)
            && Some(&before.commit) == baseline.as_ref()
        {
            self.before = Ok(before);
            self.repo = source.shared_repo();
            *state = Source::Open(source);
        }
    }

    fn propose<T>(
        &mut self,
        (work, goal): (Work, &str),
        cancel: &CancellationToken,
        (recording, landings): (EditRecording, Vec<ReviewedLanding>),
        policy: &Policy,
        resumed: bool,
        pack: impl FnOnce(Proposal<'_>) -> T,
    ) -> Option<(bool, T)> {
        // Even when the first walk failed, a successful second one can
        // identify exclusions that must also apply to recorded writes.
        let mut state = self.source.state.try_lock().ok();
        let after = match state.as_deref_mut() {
            Some(Source::Open(source)) => {
                let result = take(source, cancel);
                if let Ok(snapshot) = &result {
                    self.repo = source.shared_repo();
                    self.answers.push(snapshot.reference.clone());
                }
                result
            }
            _ => Err(None),
        };
        let source = match state.as_deref() {
            Some(Source::Open(s)) => Some(s),
            _ => None,
        };
        let captured = (|| {
            let source = source?;
            let before = self.before.as_ref().ok()?;
            let after = after.as_ref().ok()?;
            let delta = source
                .changes_with_progress(before, after, |_| !cancel.is_cancelled())
                .ok()?;
            Some((self.repo.as_deref()?, before, after, delta))
        })();
        if cancel.is_cancelled() {
            return None;
        }
        let edits;
        let mut omitted;
        let landed;
        let revision = match &captured {
            Some((repo, before, after, delta)) => {
                landed = explained_by_landings(repo, delta, &recording, landings, cancel);
                Revision::Snapshots {
                    repo,
                    before,
                    after,
                    delta,
                }
            }
            None => {
                landed = BTreeSet::new();
                edits = recording.recorded_edits();
                omitted = recording.omitted_edits();
                // Keep omitted originals local for copy detection. Only
                // recorded paths can be attributed to this partial review.
                // If an abandoned walk is still updating exclusions, or
                // its lock was poisoned, no recorded path can be cleared.
                let unavailable = matches!(state.as_deref(), None | Some(Source::Unavailable));
                for path in edits.keys() {
                    if unavailable
                        || source.is_some_and(|s| s.excluded(path))
                        || self
                            .before
                            .iter()
                            .chain(after.iter())
                            .any(|s| s.protects(path))
                    {
                        omitted.push(path.clone());
                    }
                }
                let limit = self
                    .before
                    .as_ref()
                    .err()
                    .or_else(|| after.as_ref().err())
                    .copied()
                    .flatten();
                Revision::Recorded {
                    edits: &edits,
                    omitted: &omitted,
                    limit,
                    resumed,
                }
            }
        };
        // Neither evidence packing nor an observer needs the source lock.
        drop(state);
        let commands: Vec<_> = self
            .observations
            .commands
            .iter()
            .map(|c| Command::from(c.as_ref()))
            .collect();
        let proposal = Proposal {
            commands: &commands,
            landed: &landed,
            gaps: self.observations.gaps,
            work,
            goal,
            revision,
            policy,
            scanner: &self.source.scanner,
        };
        if let Some(observe) = &self.prepare {
            observe(proposal);
        }
        (!cancel.is_cancelled()).then(|| (captured.is_none(), pack(proposal)))
    }
}

impl Drop for History {
    fn drop(&mut self) {
        // Also covers a dropped run or blocking task.
        self.release();
    }
}

impl Tracker {
    pub(crate) fn new(
        paths: ConfigPaths,
        trust: TrustState,
        session: String,
        scanner: Arc<Scanner>,
        recovery: Option<Recovery>,
    ) -> Self {
        let state = if recovery.is_some() {
            Source::Unavailable
        } else {
            Source::New
        };
        let source = Arc::new(SessionSource {
            paths,
            trust,
            session,
            scanner,
            state: Mutex::new(state),
        });
        Self {
            recovery,
            history: Box::new(History::new(source, None)),
            work: None,
            goal: String::new(),
            warned: false,
            resumed: false,
            landed_through: None,
        }
    }

    pub(crate) fn baseline(
        &self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> (Option<GitSha>, Option<BlobRef>) {
        let h = &self.history;
        let Ok(state) = h.source.state.try_lock() else {
            return (None, None);
        };
        let (Source::Open(source), Ok(before)) = (&*state, &h.before) else {
            return (None, None);
        };
        // Even if checkpointing fails, the pinned baseline is still good
        // for this run. Recovery will know it has no usable checkpoint.
        let checkpoint = source
            .checkpoint(before)
            .ok()
            .and_then(|bytes| match self.landed_through {
                None => Some(bytes),
                Some(landed_through) => serde_json::to_vec(&Checkpoint {
                    landed_through,
                    snapshot: String::from_utf8(bytes).ok()?,
                })
                .ok(),
            })
            .and_then(|bytes| store.put_verified_blob(lock, &bytes).ok());
        (Some(before.commit.clone()), checkpoint)
    }

    /// The critic went off before the resumed request continued. One chosen later
    /// starts afresh, as it does after a launch without a critic.
    pub(crate) fn forget_recovery(&mut self) {
        if self.recovery.take().is_some() {
            let state = &self.history.source.state;
            *state.lock().unwrap_or_else(|e| e.into_inner()) = Source::New;
        }
    }

    pub(crate) fn fallback(&self) -> &'static str {
        fallback(self.resumed)
    }

    pub(crate) fn work(&self) -> Option<Work> {
        self.work
    }

    pub(crate) fn prepare(&mut self, prepare: Prepare) {
        self.history.prepare = Some(prepare);
    }

    pub(crate) fn record_command(&mut self, record: RecordedCommand, ran: &Ran) {
        self.history.observations.command(record, ran);
    }

    pub(crate) fn mark_edited(&self) {
        self.history.observations.edited();
    }

    pub(crate) fn typed(&mut self, seq: u64, block: usize, text: &str) {
        if self.work.is_some() {
            self.goal.push('\n');
        }
        self.work.get_or_insert(Work::Request { seq, block });
        self.goal.push_str(text);
    }

    // Install the replacement before yielding. A timeout, panic or dropped
    // future can strand the worker's pins, never the session's source.
    async fn blocking<T: Send + 'static>(
        &mut self,
        run: impl FnOnce(&mut History) -> T + Send + 'static,
    ) -> Option<T> {
        let fresh = History::new(self.history.source.clone(), self.history.prepare.clone());
        let mut history = std::mem::replace(&mut self.history, Box::new(fresh));
        let (history, result) = tokio::task::spawn_blocking(move || {
            let result = run(&mut history);
            (history, result)
        })
        .await
        .ok()?;
        self.history = history;
        Some(result)
    }

    async fn capture<T: Send + 'static>(
        &mut self,
        turn: &CancellationToken,
        deadline: Option<Instant>,
        run: impl FnOnce(&mut History, &CancellationToken) -> T + Send + 'static,
    ) -> Option<T> {
        let Some(deadline) = deadline else {
            // A local observation callback owns its pins until it returns.
            let token = turn.clone();
            return self.blocking(move |h| run(h, &token)).await;
        };
        let work = turn.child_token();
        let cancel = work.clone();
        bounded(work, deadline, self.blocking(move |h| run(h, &cancel)))
            .await
            .flatten()
    }

    pub(crate) async fn start(
        &mut self,
        ctx: &mut ToolCtx,
        store: &SessionStore,
        lock: &LiveLock,
        inbox: Option<&dyn Inbox>,
        deadline: Option<Instant>,
    ) -> bool {
        self.resumed = self.recovery.is_some();
        if let Some(active) = self.recovery.take() {
            ctx.record_edits(true);
            self.work = Some(active.work);
            self.goal = active.goal;
            self.history.observations = active.observations;
            let saved = active
                .checkpoint
                .and_then(|blob| store.get_blob(lock.id(), &blob, None).ok())
                .map(|bytes| match serde_json::from_slice::<Checkpoint>(&bytes) {
                    Ok(saved) => {
                        self.landed_through = Some(saved.landed_through);
                        saved.snapshot.into_bytes()
                    }
                    Err(_) => bytes,
                });
            self.warned = self
                .capture(&ctx.cancel, deadline, move |h, _| {
                    h.restore(saved, active.baseline);
                    h.before.is_err()
                })
                .await
                .unwrap_or(true);
            return self.warned;
        }
        self.work = None;
        self.goal.clear();
        self.landed_through = inbox.and_then(Inbox::landed_through);
        ctx.record_edits(true);
        self.warned = self
            .capture(&ctx.cancel, deadline, move |h, cancel| {
                h.start(cancel);
                h.before.is_err()
            })
            .await
            .unwrap_or(true);
        self.warned
    }

    /// Pack evidence on the worker while the immutable snapshots are
    /// pinned. Only a completed walk may return an input to the caller.
    pub(crate) async fn propose<T: Send + 'static>(
        &mut self,
        ctx: &ToolCtx,
        policy: Policy,
        inbox: Option<&dyn Inbox>,
        deadline: Option<Instant>,
        pack: impl FnOnce(Proposal<'_>) -> T + Send + 'static,
    ) -> Option<(bool, T)> {
        let work = self.work?;
        let goal = self.goal.clone();
        let recording = ctx.edit_recording().unwrap_or_default();
        let landings = inbox
            .map(|i| i.reviewed_landings(self.landed_through))
            .unwrap_or_default();
        self.history
            .observations
            .landed(inbox.and_then(Inbox::landed_through));
        let resumed = self.resumed;
        let (failed, input) = self
            .capture(&ctx.cancel, deadline, move |h, cancel| {
                h.propose(
                    (work, &goal),
                    cancel,
                    (recording, landings),
                    &policy,
                    resumed,
                    pack,
                )
            })
            .await??;
        let notify = failed && !self.warned;
        self.warned |= failed;
        Some((notify, input))
    }

    pub(crate) async fn release(&mut self, ctx: &mut ToolCtx) {
        self.work = None;
        self.goal.clear();
        ctx.record_edits(false);
        self.blocking(History::release).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, Instant};

    #[tokio::test]
    async fn a_snapshot_or_preparation_stops_waiting_on_expiry_or_interruption() {
        for interrupt in [false, true] {
            let turn = CancellationToken::new();
            if interrupt {
                turn.cancel();
            }
            let deadline = Instant::now() + Duration::from_secs(if interrupt { 300 } else { 0 });
            let work = turn.child_token();
            let observer = work.clone();
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                bounded(work, deadline, std::future::pending::<()>()),
            )
            .await
            .unwrap();
            assert!(result.is_none());
            assert!(observer.is_cancelled());
            assert_eq!(turn.is_cancelled(), interrupt);
        }
    }

    #[tokio::test]
    async fn dropping_the_initial_capture_future_keeps_the_workers_validated_rules() {
        use crate::critic::{Context, Depth, Review};
        use fusor_git::fusorignore::SessionIgnore;
        use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        fs::create_dir(&root).unwrap();
        let vars = [("HOME".into(), base.join("home").display().to_string())].into();
        fs::create_dir(base.join("home")).unwrap();
        let paths = ConfigPaths::from_env(&vars, &root, &fusor_config::StdFs::new(&vars));
        let mut t = Tracker::new(
            paths.clone(),
            TrustState::Trusted,
            "test-session".into(),
            Arc::new(Scanner::empty()),
            None,
        );
        fs::write(root.join(".gitignore"), "private.*\n").unwrap();
        let cancel = CancellationToken::new();
        let (ready, waiting) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        tokio::select! {
            _ = t.capture(&cancel,Some(deadline(30)), move |h,token| {
                h.start(token);
                assert!(h.before.is_ok());
                ready.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(15));
            }) => panic!("worker must still be blocked"),
            result = waiting => result.unwrap(),
        }
        fs::remove_file(root.join(".gitignore")).unwrap();
        t.capture(&cancel, Some(deadline(10)), History::start)
            .await
            .unwrap();
        fs::write(root.join("private.txt"), "withheld bytes").unwrap();
        fs::write(root.join("public.txt"), "included bytes").unwrap();
        let message = t
            .capture(&cancel, Some(deadline(10)), move |h, token| {
                let policy = Policy::new(
                    fusor_policy::PermissionMode::BypassPermissions,
                    false,
                    &root,
                    &paths.home,
                    &paths.fusor_dir,
                );
                let ignore = SessionIgnore::load(&root, &paths.fusor_dir, None, None).unwrap();
                let (_, input) = h
                    .propose(
                        (Work::Request { seq: 2, block: 0 }, "goal"),
                        token,
                        (EditRecording::default(), Vec::new()),
                        &policy,
                        false,
                        |p| {
                            Review {
                                model: &fusor_protocol::ModelRef {
                                    provider: fusor_protocol::ProviderId::Anthropic,
                                    model: "claude-opus-5-5".into(),
                                },
                                prices: &load_price_table(BUILTIN_PRICES, None).unwrap(),
                                instructions: &[],
                                context_percent: 75,
                                depth: Depth::Diff,
                                policy: p.policy,
                                ignore: &ignore,
                                scanner: p.scanner,
                                nonces: &Default::default(),
                            }
                            .prepare(p.goal, p.revision, Context::default())
                            .unwrap()
                            .message
                            .unwrap()
                        },
                    )
                    .unwrap();
                serde_json::to_string(&input).unwrap()
            })
            .await
            .unwrap();
        drop(release);
        assert!(message.contains("included bytes"));
        assert!(!message.contains("private.txt") && !message.contains("withheld bytes"));
    }
}
