//! Recover the original snapshot without walking the working tree or creating
//! replacement storage. Only the private session store may hold this metadata.

use std::collections::BTreeMap;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use fusor_protocol::task::{Flag, GitSha};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{LiveSnapshot, Omission, SnapshotSource, SourceRepo, check_repos, private, redacted};
use crate::fusorignore::Sources;
use crate::{CaptureError, HarnessRepo};

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    location: [u8; 32],
    reference: String,
    commit: GitSha,
    tree: GitSha,
    bytes_streamed: u64,
    omissions: BTreeMap<PathBuf, Omission>,
    flags: Vec<Flag>,
    patterns: Vec<String>,
    exclusions: private::Exclusions,
}

fn unavailable() -> CaptureError {
    io::Error::other("review snapshot unavailable").into()
}

impl SnapshotSource {
    fn location_id(&self) -> [u8; 32] {
        let (root, storage, _) = &self.location.dirs;
        Sha256::new()
            .chain_update(root.as_os_str().as_bytes())
            .chain_update([0])
            .chain_update(storage.as_os_str().as_bytes())
            .chain_update([0])
            .chain_update(&self.location.identity)
            .finalize()
            .into()
    }

    fn owns_pin(&self, reference: &str) -> bool {
        reference
            .strip_prefix(&format!("refs/fusor/live/{}/", self.session))
            .is_some_and(|name| name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    /// Save the metadata needed by [Self::restore]. The result includes
    /// excluded names and patterns. Keep it in a private, digest-checked blob.
    pub fn checkpoint(&self, before: &LiveSnapshot) -> Result<Vec<u8>, CaptureError> {
        if !self.owns_pin(&before.reference) || self.repo().is_none_or(|r| r.path() != before.repo)
        {
            return Err(unavailable());
        }
        let saved = Checkpoint {
            location: self.location_id(),
            reference: before.reference.clone(),
            commit: before.commit.clone(),
            tree: before.tree.clone(),
            bytes_streamed: before.bytes_streamed,
            omissions: before.omissions.clone(),
            flags: before.flags.clone(),
            patterns: self.ignore.saved_patterns(),
            exclusions: self.history.exclusions(),
        };
        // Match the original names and rules. Escaping a quote or a
        // newline for JSON must not hide a credential from the scanner.
        let sensitive = |s: &str| !self.scanner.scan(s).is_empty();
        if saved
            .omissions
            .keys()
            .any(|p| sensitive(&p.to_string_lossy()))
            || saved.patterns.iter().any(|s| sensitive(s))
            || saved.exclusions.sensitive(&self.scanner)
            || saved.flags.iter().any(|f| match f {
                Flag::CaptureRefused { reason, .. } => sensitive(reason),
                Flag::Filtered { attr, .. } => sensitive(attr),
                Flag::SecretContent { kind, .. } => sensitive(kind),
                _ => false,
            })
        {
            return Err(unavailable());
        }
        serde_json::to_vec(&saved).map_err(|_| unavailable())
    }

    /// Reopen a pin on a fresh source. Losing either the pin or its original
    /// location must lead to partial coverage, never a new baseline.
    pub fn restore(&mut self, bytes: &[u8]) -> Result<LiveSnapshot, CaptureError> {
        self.restore_pin(bytes)
            .map_err(|e| redacted(&self.scanner, e))
    }

    fn restore_pin(&mut self, bytes: &[u8]) -> Result<LiveSnapshot, CaptureError> {
        let saved: Checkpoint = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
        if self.repo.is_some()
            || !self.owns_pin(&saved.reference)
            || self.location_id() != saved.location
        {
            return Err(unavailable());
        }
        let (_, source) = self.location.check()?;
        let (root, storage, _) = &self.location.dirs;
        let repo = if let SourceRepo::Committed(user) = &source {
            check_repos(storage, user)?;
            let path = storage
                .join("repos")
                .join(format!("{}.git", user.repo_hash()));
            HarnessRepo::open_saved(storage, root, &self.session, &user.branch()?, &path)?
        } else {
            HarnessRepo::read_folder(storage, root, &self.session, &self.location.identity)?
        };
        if repo.resolve(&saved.reference)?.as_ref() != Some(&saved.commit)
            || repo
                .resolve(&format!("{}^{{tree}}", saved.commit))?
                .as_ref()
                != Some(&saved.tree)
        {
            return Err(unavailable());
        }
        self.history = private::History::restore(root, saved.exclusions)?;
        for patterns in saved.patterns {
            self.ignore.remember(Sources {
                user: None,
                repo: Some(patterns.into_bytes()),
            });
        }
        let snapshot = LiveSnapshot {
            reference: saved.reference,
            commit: saved.commit,
            tree: saved.tree,
            bytes_streamed: saved.bytes_streamed,
            omissions: saved.omissions,
            flags: saved.flags,
            may_skip_ignored: matches!(source, SourceRepo::Committed(_)),
            repo: repo.path().to_owned(),
        };
        self.repo = Some(repo.into());
        Ok(snapshot)
    }
}
