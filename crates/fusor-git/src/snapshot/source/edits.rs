//! Session integration uses the same source as a request snapshot. Hold a
//! single source per editing session to retain rules across every refresh.
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, TrustState};
use fusor_protocol::task::GitSha;
use fusor_secrets::Scanner;

use super::{LiveSnapshot, Omission, Progress, SessionIgnore, SnapshotSource, private, redacted};
use crate::snapshot::Snapshot;
use crate::{Caps, CaptureError, GitError, HarnessRepo, UserEnv};

impl SnapshotSource {
    pub(crate) fn for_copy(
        paths: &ConfigPaths,
        session: &str,
        scanner: &Scanner,
        env: UserEnv,
        expected: &str,
    ) -> Result<Self, CaptureError> {
        let source = Self::open(paths, TrustState::Trusted, session, scanner, env)
            .map_err(|e| redacted(scanner, e))?;
        if source.location.identity != expected.as_bytes() {
            return Err(GitError::Refused("the folder changed before making a copy".into()).into());
        }
        Ok(source)
    }

    pub(crate) fn is_session(&self, paths: &ConfigPaths, session: &str) -> io::Result<bool> {
        Ok(self.session == session && paths.snapshot_dirs()? == self.location.dirs)
    }

    pub(crate) fn private_path(&self) -> PathBuf {
        let (project, storage, _) = &self.location.dirs;
        HarnessRepo::private_path(storage, project, &self.session)
    }

    pub(crate) fn prepare_storage(&self, fusor_dir: &Path) -> io::Result<()> {
        self.location.check_dirs()?;
        let storage = &self.location.dirs.1;
        HarnessRepo::prepare_storage(storage)?;
        self.location.check_dirs()?;
        if fusor_dir.canonicalize()? != *storage {
            return Err(io::Error::other("private storage changed"));
        }
        Ok(())
    }

    pub(crate) fn open_history(&self, fusor_dir: &Path) -> Result<HarnessRepo, GitError> {
        let loc = &self.location;
        loc.check()?;
        loc.space(&mut crate::harness::free_bytes)?;
        self.prepare_storage(fusor_dir)?;
        let (h, _) = HarnessRepo::private(&loc.dirs.1, &loc.dirs.0, &self.session, &loc.identity)?;
        Ok(h)
    }

    pub(crate) fn take_for_copy(
        &mut self,
        h: &HarnessRepo,
        to_ref: &str,
        caps: Caps,
        ignore: &SessionIgnore,
        mut progress: impl FnMut(Progress) -> bool,
    ) -> Result<Snapshot, CaptureError> {
        h.check_private_storage()?;
        ignore.refresh().map_err(io::Error::other)?;
        self.ignore.include(ignore);
        let mut counts = Progress::default();
        let mut snap = self.take(caps, |p| {
            counts = p;
            progress(p)
        })?;
        let repo = self
            .repo()
            .ok_or_else(|| io::Error::other("missing private history"))?;
        let publish = (|| -> Result<(), CaptureError> {
            if repo.private_identity()? != h.private_identity()? {
                return Err(GitError::Refused(
                    "private history changed while making a copy".into(),
                )
                .into());
            }
            self.held_omissions(h, &mut snap, caps, || counts.report(&mut progress))?;
            h.remember_omissions(&snap.omissions)?;
            repo.refresh_omissions()?;
            ignore.include(&self.ignore);
            counts.report(&mut progress)?;
            h.pin(to_ref, &snap.commit)?;
            Ok(())
        })();
        // The request pin belongs to the repository that made it, even
        // if publication failed because a different history is now open.
        let release = repo.unpin(&snap.reference);
        publish?;
        release?;
        Ok(Snapshot {
            commit: snap.commit,
            tree: snap.tree,
            flags: snap.flags,
        })
    }

    /// An unlanded addition has no live directory entry for the walk to
    /// omit. Stream the delta, retaining just the newly excluded names.
    fn held_omissions(
        &self,
        h: &HarnessRepo,
        snap: &mut LiveSnapshot,
        caps: Caps,
        mut poll: impl FnMut() -> io::Result<()>,
    ) -> Result<(), CaptureError> {
        let Some(tip) = h.resolve(&format!("refs/fusor/integration/{}", self.session))? else {
            return Ok(());
        };
        let mut entries = caps.entries.min(Caps::default().entries);
        let mut bytes = caps.total_streamed.min(Caps::default().total_streamed);
        let limit = || io::Error::other("private changes exceed the snapshot limit");
        let unavailable = |_| GitError::Refused("cannot verify live rules for held edits".into());
        let mut rules = None;
        let mut visited = 0usize;
        crate::diff::visit_changes(h, &snap.tree.clone(), &tip, |change| {
            visited += 1;
            if visited.is_multiple_of(256) {
                poll()?;
            }
            let path = change.path;
            if change.before.is_some() || snap.protects(&path) {
                return Ok(());
            }
            let live = match &mut rules {
                Some(rules) => rules,
                None => rules.insert(self.task_rules(h).map_err(unavailable)?),
            };
            if self.excluded(&path) || live.excludes(&path).map_err(unavailable)? {
                entries = entries.checked_sub(1).ok_or_else(limit)?;
                bytes = bytes
                    .checked_sub(path.as_os_str().len() as u64 + crate::LINE_OVERHEAD)
                    .ok_or_else(limit)?;
                snap.omissions.insert(path, Omission::Ignored);
            }
            Ok(())
        })?;
        if let Some(mut live) = rules {
            live.validate()?;
        }
        Ok(())
    }

    pub(crate) fn task_rules<'a>(
        &'a self,
        h: &'a HarnessRepo,
    ) -> Result<private::Destinations<'a>, CaptureError> {
        let (root, source) = self.location.check()?;
        let (project, storage, _) = &self.location.dirs;
        self.ignore
            .remember(private::exclusions(&root, storage, &self.scanner)?);
        let (rules, attrs) = source.rules(project, &self.location.env)?;
        private::Destinations::new(h, project, &rules, &attrs, &self.scanner, None)
    }

    pub(crate) fn excluded(&self, path: &Path) -> bool {
        self.history.excluded(path) || self.ignore.matches_as_written(path, false)
    }

    /// Check all the names, even after the first refusal. Each newly
    /// excluded name must stay protected if its rule disappears on resume.
    /// Inspecting a saved diff always leaves the history unchanged.
    pub(crate) fn check_paths(
        &self,
        h: &HarnessRepo,
        paths: impl IntoIterator<Item = PathBuf>,
        remember: bool,
    ) -> Result<bool, GitError> {
        if h.path() != self.private_path() {
            return Err(GitError::Refused("wrong history for this session".into()));
        }
        let unavailable =
            |_| GitError::Refused("cannot verify the live folder's rules for this copy".into());
        let mut live = self.task_rules(h).map_err(unavailable)?;
        let mut newly_excluded = BTreeMap::new();
        let mut blocked = false;
        for path in paths {
            if h.excluded(&path)? {
                blocked = true;
            } else if self.excluded(&path) || live.excludes(&path).map_err(unavailable)? {
                newly_excluded.insert(path, Omission::Ignored);
                blocked = true;
            }
        }
        live.validate().map_err(unavailable)?;
        if remember && !newly_excluded.is_empty() {
            h.remember_omissions(&newly_excluded)?;
            if let Some(repo) = self.repo() {
                repo.refresh_omissions()?;
            }
        }
        Ok(blocked)
    }

    pub(crate) fn check_base(&self, h: &HarnessRepo, base: &GitSha) -> Result<(), GitError> {
        h.check_private_storage()?;
        // A gate can start after a rule changes but before the next sync.
        let paths = h.ls_tree(base)?.into_iter().map(|e| e.path);
        if self.check_paths(h, paths, true)? {
            return Err(GitError::Refused(
                "a path in this copy is no longer safe to share".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn check_write(
        &mut self,
        path: &Path,
        landing: Option<&HarnessRepo>,
    ) -> Result<(), GitError> {
        let h = match landing {
            Some(h) => h,
            None => {
                let loc = &self.location;
                if self.repo.is_none() {
                    self.repo = Some(HarnessRepo::read_folder(
                        &loc.dirs.1,
                        &loc.dirs.0,
                        &self.session,
                        &loc.identity,
                    )?);
                }
                self.repo()
                    .ok_or_else(|| io::Error::other("missing private history"))?
            }
        };
        if self.check_paths(h, [path.to_owned()], landing.is_some())? {
            return Err(GitError::Refused(
                "a destination overlaps an excluded path".into(),
            ));
        }
        Ok(())
    }
}
