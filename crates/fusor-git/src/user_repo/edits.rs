//! Bind a discovery to a session without creating a copy. Only the first
//! snapshot needs storage. Every clone sees the same private walk history.
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use fusor_config::ConfigPaths;
use fusor_protocol::task::GitSha;
use fusor_secrets::Scanner;

use super::{SourceRepo, UserRepo, classify};
use crate::snapshot::SnapshotSource;
use crate::walk::Dir;
use crate::{CaptureError, GitError, HarnessRepo, UserEnv, UserGit};

#[derive(Clone)]
pub(super) enum History {
    Committed,
    Private {
        unborn: Option<String>,
        source: Option<Arc<Mutex<SnapshotSource>>>,
    },
}

impl std::fmt::Debug for History {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Committed => f.write_str("Committed"),
            Self::Private { unborn, .. } => f.debug_tuple("Private").field(unborn).finish(),
        }
    }
}

impl UserRepo {
    /// Discover an editing root. Like `discover`, but a verified unborn
    /// branch or a repository-free folder can use session-private history.
    /// This operation creates no repository or lock.
    pub fn discover_for_edits(root: &Path) -> Result<Self, GitError> {
        Self::edits(root, UserEnv::from_process())
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn discover_for_edits_with(root: &Path, env: UserEnv) -> Result<Self, GitError> {
        Self::edits(root, env)
    }

    fn edits(root: &Path, env: UserEnv) -> Result<Self, GitError> {
        let root = root.canonicalize()?;
        let mut user = match classify(&root, env.clone())? {
            SourceRepo::Committed(user) => return Ok(user),
            SourceRepo::Unborn(mut user, branch) => {
                user.history = History::Private {
                    unborn: Some(branch),
                    source: None,
                };
                user
            }
            SourceRepo::Plain => Self {
                git: UserGit::folder(&root, env),
                common_dir: root.join(".git"),
                root,
                history: History::Private {
                    unborn: None,
                    source: None,
                },
                identity: String::new(),
            },
        };
        user.identity = user.directory_identity()?;
        Ok(user)
    }

    pub fn is_private(&self) -> bool {
        matches!(self.history, History::Private { .. })
    }

    pub(crate) fn is_plain(&self) -> bool {
        matches!(self.history, History::Private { unborn: None, .. })
    }

    pub(crate) fn unborn_ref(&self) -> Option<std::path::PathBuf> {
        match &self.history {
            History::Private {
                unborn: Some(branch),
                ..
            } => Some(self.common_dir.join(branch)),
            _ => None,
        }
    }

    /// The exact bytes recorded in a private history. Keep the symbolic
    /// unborn name after the identities of the two metadata directories.
    pub(super) fn directory_identity(&self) -> io::Result<String> {
        let mut id = String::new();
        for path in std::iter::once(self.root()).chain(
            [self.git.git_dir(), self.common_dir()]
                .into_iter()
                .filter(|_| !self.is_plain()),
        ) {
            let st = Dir::open_root(path)?.stat()?;
            id.push_str(&format!("{}:{}\n", st.dev, st.ino));
        }
        if let History::Private {
            unborn: Some(branch),
            ..
        } = &self.history
        {
            id.push_str(branch);
        }
        Ok(id)
    }

    /// A checkout's branch is checked separately. For an unborn branch,
    /// proving that its direct target is still absent is part of identity.
    pub fn check_identity(&self) -> Result<(), GitError> {
        self.check_directories()?;
        if Self::edits(&self.root, self.git.env().clone())?.identity == self.identity {
            Ok(())
        } else {
            Err(GitError::Refused(
                "the folder, Git directory or unborn branch changed during the session".into(),
            ))
        }
    }

    /// Between writes, compare the saved directories directly. A plain
    /// folder must still be outside any repository, including an ancestor.
    pub(crate) fn check_directories(&self) -> Result<(), GitError> {
        if self.directory_identity()? != self.identity
            || self.root.canonicalize()? != self.root
            || (self.is_plain() && !self.root.ancestors().all(super::no_git_metadata))
        {
            return Err(GitError::Refused(
                "the folder, Git directory or unborn branch changed during the session".into(),
            ));
        }
        Ok(())
    }

    pub fn identity(&self) -> Result<String, GitError> {
        self.check_identity()?;
        Ok(self.identity.clone())
    }

    /// Called by a trusted session after checking its project and settings.
    /// The session may have scouted for some time since discovery.
    pub fn for_copy(
        &self,
        paths: &ConfigPaths,
        session: &str,
        scanner: &Scanner,
    ) -> Result<Self, CaptureError> {
        self.check_identity()?;
        if paths.project_root.canonicalize()? != self.root {
            return Err(GitError::Refused("different project folder for this copy".into()).into());
        }
        if matches!(
            self.history,
            History::Private {
                source: Some(_),
                ..
            }
        ) && self.source()?.is_session(paths, session)?
        {
            return Ok(self.clone());
        }
        let mut copy = self.clone();
        if let History::Private { source, .. } = &mut copy.history {
            let opened = SnapshotSource::for_copy(
                paths,
                session,
                scanner,
                self.git.env().clone(),
                &self.identity,
            )?;
            *source = Some(Arc::new(Mutex::new(opened)));
        }
        Ok(copy)
    }

    pub(crate) fn source(&self) -> Result<MutexGuard<'_, SnapshotSource>, GitError> {
        let History::Private {
            source: Some(source),
            ..
        } = &self.history
        else {
            return Err(GitError::Refused(
                "no private session for this folder".into(),
            ));
        };
        source
            .lock()
            .map_err(|_| GitError::Refused("snapshot interrupted".into()))
    }

    /// No borrower may be built from an earlier version of a path the
    /// private walk has subsequently had to omit.
    pub fn check_base(&self, repo: &HarnessRepo, base: &GitSha) -> Result<(), GitError> {
        if self.is_private() {
            self.source()?.check_base(repo, base)
        } else {
            self.check_identity()
        }
    }

    /// Recheck a private destination, including a path absent from the
    /// latest snapshot. Committed destinations need the landing lock
    /// and the harness to distinguish tracked entries.
    pub fn check_write(&self, path: &Path) -> Result<(), GitError> {
        if self.is_private() {
            self.source()?.check_write(path)
        } else {
            Err(GitError::Refused(
                "a checkout requires a landing lock".into(),
            ))
        }
    }
}
