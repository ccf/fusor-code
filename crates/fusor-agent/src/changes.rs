//! The lead's local review inputs. The unit of work is a person's request,
//! independent of model turns, compaction, task delivery and the live branch.
//! Never log these raw inputs or pass them directly to a model.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_config::{ConfigPaths, TrustState};
use fusor_git::snapshot::{LiveSnapshot, SnapshotChanges, SnapshotSource};
use fusor_git::{Caps, CaptureError, HarnessRepo};
use fusor_policy::Policy;
use fusor_protocol::critic::Work;
use fusor_protocol::task::{Flag, GitSha};
use fusor_protocol::{BlobRef, ContentBlock, LogEvent};
use fusor_secrets::Scanner;
use fusor_store::{LiveLock, LogRecord, SessionStore};
use fusor_tools::review::RecordedCommand;
use fusor_tools::{EditRecording, RecordedEdit, ToolCtx};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::critic::Command;

pub const REQUEST_LABEL: &str = "These files changed during the request. Some changes may be the user’s. Check the goal before attributing a change to the lead.";
pub const FALLBACK: &str =
    "Snapshot unavailable. Review covers recorded file edits only. Command changes may be missing.";
pub const RESUMED_FALLBACK: &str = "Snapshot unavailable. Review covers recorded file edits only. Command changes may be missing. Edits made before this resume are not covered.";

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
    /// Ordered local records, checked against the current files by Review.
    pub commands: &'a [Command<'a>],
    /// Current lead policy including session overrides as of this answer.
    pub policy: &'a Policy,
    pub scanner: &'a Scanner,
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
    work: Work,
    goal: String,
    baseline: Option<GitSha>,
    checkpoint: Option<BlobRef>,
}

impl Recovery {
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
            baseline: baseline.clone(),
            checkpoint: checkpoint.clone(),
        })
    }
}

pub(crate) struct Tracker {
    recovery: Option<Recovery>,
    history: Option<Box<History>>,
    work: Option<Work>,
    goal: String,
    warned: bool,
    resumed: bool,
}

struct History {
    paths: ConfigPaths,
    trust: TrustState,
    session: String,
    scanner: Arc<Scanner>,
    source: Option<SnapshotSource>,
    before: Result<LiveSnapshot, Option<CaptureLimit>>,
    answers: Vec<String>,
    commands: Vec<RecordedCommand>,
    prepare: Option<Prepare>,
}

impl History {
    fn release(&mut self) {
        self.commands.clear();
        if let Some(repo) = self.source.as_ref().and_then(SnapshotSource::repo) {
            for pin in self.answers.drain(..).chain(
                std::mem::replace(&mut self.before, Err(None))
                    .ok()
                    .map(|b| b.reference),
            ) {
                if repo.unpin(&pin).is_err() {
                    tracing::warn!("could not release a private review snapshot");
                }
            }
        }
    }

    fn start(&mut self, cancel: &CancellationToken) {
        self.release();
        if self.source.is_none() {
            self.source =
                SnapshotSource::new(&self.paths, self.trust, &self.session, &self.scanner).ok();
        }
        self.before = self
            .source
            .as_mut()
            .ok_or(None)
            .and_then(|s| take(s, cancel));
    }

    fn propose<T>(
        &mut self,
        (work, goal): (Work, &str),
        cancel: &CancellationToken,
        recording: EditRecording,
        policy: &Policy,
        resumed: bool,
        pack: impl FnOnce(Proposal<'_>) -> T,
    ) -> Option<(bool, T)> {
        // Even when the first walk failed, a successful second one can
        // identify exclusions that must also apply to recorded writes.
        let after = self
            .source
            .as_mut()
            .ok_or(None)
            .and_then(|s| take(s, cancel));
        if let Ok(snapshot) = &after {
            self.answers.push(snapshot.reference.clone());
        }
        let captured = (|| {
            let source = self.source.as_ref()?;
            let before = self.before.as_ref().ok()?;
            let after = after.as_ref().ok()?;
            let delta = source
                .changes_with_progress(before, after, |_| !cancel.is_cancelled())
                .ok()?;
            Some((source.repo()?, before, after, delta))
        })();
        if cancel.is_cancelled() {
            return None;
        }
        let edits;
        let mut omitted;
        let revision = match &captured {
            Some((repo, before, after, delta)) => Revision::Snapshots {
                repo,
                before,
                after,
                delta,
            },
            None => {
                edits = recording.recorded_edits();
                omitted = recording.omitted_edits();
                // Keep omitted originals local for copy detection. Only
                // recorded paths can be attributed to this partial review.
                for path in edits.keys() {
                    if self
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
        let commands: Vec<_> = self.commands.iter().map(Command::from).collect();
        let proposal = Proposal {
            commands: &commands,
            work,
            goal,
            revision,
            policy,
            scanner: &self.scanner,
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
        Self {
            recovery,
            history: Some(Box::new(History {
                paths,
                trust,
                session,
                scanner,
                source: None,
                before: Err(None),
                answers: Vec::new(),
                commands: Vec::new(),
                prepare: None,
            })),
            work: None,
            goal: String::new(),
            warned: false,
            resumed: false,
        }
    }

    pub(crate) fn baseline(
        &self,
        store: &SessionStore,
        lock: &LiveLock,
    ) -> (Option<GitSha>, Option<BlobRef>) {
        let Some(h) = &self.history else {
            return (None, None);
        };
        let (Some(source), Ok(before)) = (&h.source, &h.before) else {
            return (None, None);
        };
        // Even if checkpointing fails, the pinned baseline is still good
        // for this run. Recovery will know it has no usable checkpoint.
        let checkpoint = source
            .checkpoint(before)
            .ok()
            .and_then(|bytes| store.put_verified_blob(lock, &bytes).ok());
        (Some(before.commit.clone()), checkpoint)
    }

    pub(crate) fn fallback(&self) -> &'static str {
        fallback(self.resumed)
    }

    pub(crate) fn work(&self) -> Option<Work> {
        self.work
    }

    pub(crate) fn prepare(&mut self, prepare: Prepare) {
        if let Some(history) = &mut self.history {
            history.prepare = Some(prepare);
        }
    }

    pub(crate) fn record_command(&mut self, record: RecordedCommand) {
        if let Some(history) = &mut self.history {
            history.commands.push(record);
        }
    }

    pub(crate) fn typed(&mut self, seq: u64, block: usize, text: &str) {
        if self.work.is_some() {
            self.goal.push('\n');
        }
        self.work.get_or_insert(Work::Request { seq, block });
        self.goal.push_str(text);
    }

    // SnapshotSource owns exclusion history for the whole session. Move it to
    // a blocking worker for each walk. No landing lock survives a take().
    async fn blocking<T: Send + 'static>(
        &mut self,
        run: impl FnOnce(&mut History) -> T + Send + 'static,
    ) -> Option<T> {
        let mut history = self.history.take()?;
        let (history, result) = tokio::task::spawn_blocking(move || {
            let result = run(&mut history);
            (history, result)
        })
        .await
        .ok()?;
        self.history = Some(history);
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
        let h = self.history.as_ref()?;
        // If the walk outlives this request, never adopt its snapshot as
        // the next baseline. Recorded edits still work without a source.
        let fallback = History {
            paths: h.paths.clone(),
            trust: h.trust,
            session: h.session.clone(),
            scanner: h.scanner.clone(),
            prepare: h.prepare.clone(),
            source: None,
            before: Err(None),
            answers: vec![],
            commands: vec![],
        };
        let work = turn.child_token();
        let cancel = work.clone();
        let result = bounded(work, deadline, self.blocking(move |h| run(h, &cancel))).await;
        if self.history.is_none() {
            self.history = Some(Box::new(fallback));
        }
        result.flatten()
    }

    pub(crate) async fn start(
        &mut self,
        ctx: &mut ToolCtx,
        store: &SessionStore,
        lock: &LiveLock,
        deadline: Option<Instant>,
    ) -> bool {
        self.resumed = self.recovery.is_some();
        if let Some(active) = self.recovery.take() {
            ctx.record_edits(true);
            self.work = Some(active.work);
            self.goal = active.goal;
            let saved = active
                .checkpoint
                .and_then(|blob| store.get_blob(lock.id(), &blob, None).ok());
            self.warned = self
                .capture(&ctx.cancel, deadline, move |h, _| {
                    h.source = SnapshotSource::new(&h.paths, h.trust, &h.session, &h.scanner).ok();
                    h.before = h
                        .source
                        .as_mut()
                        .zip(saved)
                        .and_then(|(s, bytes)| s.restore(&bytes).ok())
                        .filter(|snap| Some(&snap.commit) == active.baseline.as_ref())
                        .ok_or(None);
                    h.before.is_err()
                })
                .await
                .unwrap_or(true);
            return self.warned;
        }
        self.work = None;
        self.goal.clear();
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
        deadline: Option<Instant>,
        pack: impl FnOnce(Proposal<'_>) -> T + Send + 'static,
    ) -> Option<(bool, T)> {
        let work = self.work?;
        let goal = self.goal.clone();
        let recording = ctx.edit_recording().unwrap_or_default();
        let resumed = self.resumed;
        let (failed, input) = self
            .capture(&ctx.cancel, deadline, move |h, cancel| {
                h.propose((work, &goal), cancel, recording, &policy, resumed, pack)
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
}
