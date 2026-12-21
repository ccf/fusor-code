//! A bounded cache for listing priority. No log replay or backfill at startup.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use fusor_protocol::{InstructionPlacement, SkillPlacement};
use sha2::{Digest, Sha256};

use crate::{
    Flock, SessionId, SessionStore, StoreError, canonical, create_private_dir, write_atomic,
};

const WINDOW: usize = 256;
// Skill names are at most 64 ASCII bytes. Bound even a damaged cache.
const MAX_BYTES: u64 = 32 * 1024;

fn recent(path: &Path) -> io::Result<Vec<String>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_BYTES).read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

impl SessionStore {
    fn usage_path(&self, root: &Path) -> PathBuf {
        let key = Sha256::digest(canonical(root).as_os_str().as_encoded_bytes());
        self.root
            .join("skill-usage")
            .join(format!("{}.json", crate::blob::hex(&key)))
    }

    /// Counts from the last 256 lead invocations in this project, oldest first on disk.
    /// Missing or unreadable data gives every skill the same priority.
    pub fn skill_usage(&self, root: &Path) -> BTreeMap<String, u64> {
        let names = recent(&self.usage_path(root)).unwrap_or_default();
        let mut counts = BTreeMap::new();
        for name in names.into_iter().rev().take(WINDOW) {
            *counts.entry(name).or_default() += 1;
        }
        counts
    }

    pub(super) fn record_skill_usage(
        &self,
        id: &SessionId,
        placements: &[InstructionPlacement],
    ) -> Result<(), StoreError> {
        let mut names = placements
            .iter()
            .filter_map(|p| match &p.skill {
                Some(SkillPlacement::Invocation { name, .. }) => Some(name),
                _ => None,
            })
            .peekable();
        if names.peek().is_none() {
            return Ok(());
        }
        let meta = self.meta(id)?;
        if meta.parent.is_some() {
            return Ok(());
        }
        let path = self.usage_path(&meta.project_root);
        create_private_dir(path.parent().expect("cache has a parent"))?;
        // Session locks are independent. Serialize updates to this project's window,
        // and let readers see the previous complete file until the rename.
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path.with_extension("lock"))?;
        file.lock()?;
        let _lock = Flock(file);
        let mut window = recent(&path).unwrap_or_default();
        window.extend(names.cloned());
        let tail = &window[window.len().saturating_sub(WINDOW)..];
        write_atomic(&path, &serde_json::to_vec(tail).map_err(io::Error::other)?)?;
        Ok(())
    }
}
