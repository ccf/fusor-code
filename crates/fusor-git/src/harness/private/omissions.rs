//! Private history keeps the names that cannot be replaced across process
//! restarts. Store only fingerprints outside the object database. A name
//! can contain credentials even when the file was never opened.
use std::collections::{BTreeMap, HashSet};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, renameat, unlinkat};
use sha2::{Digest, Sha256};

use super::{Dir, HarnessRepo, create};
use crate::fold;
use crate::snapshot::Omission;

const NAME: &str = "fusor-omissions";

// A descendant of an omission is protected. A parent is protected too,
// without protecting unrelated siblings beneath that same parent.
#[derive(Default, Debug)]
pub(in crate::harness) struct Omissions(HashSet<[u8; 32]>);

fn key(path: &Path, parent: bool) -> [u8; 32] {
    let name = fold::rules_fold_bytes(path.as_os_str().as_bytes());
    Sha256::new()
        .chain_update([u8::from(parent)])
        .chain_update(name.as_bytes())
        .finalize()
        .into()
}

impl Omissions {
    fn read(dir: &Dir) -> io::Result<Self> {
        let mut set = Self::default();
        let file = match dir.open_file(NAME.as_bytes()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(set),
            result => result?,
        };
        let meta = file.metadata()?;
        if !meta.is_file() || !meta.len().is_multiple_of(32) {
            return Err(io::Error::other("invalid saved omissions"));
        }
        let mut reader = BufReader::new(file);
        for _ in 0..meta.len() / 32 {
            let mut item = [0; 32];
            reader.read_exact(&mut item)?;
            set.0.insert(item);
        }
        Ok(set)
    }

    fn save(&self, dir: &Dir) -> io::Result<()> {
        let temp = format!(".omissions-{:032x}", fastrand::u128(..));
        let mut writer = BufWriter::new(create(dir, &temp)?);
        let write = || -> io::Result<()> {
            for item in &self.0 {
                writer.write_all(item)?;
            }
            writer.into_inner()?.sync_all()?;
            renameat(dir.fd(), temp.as_str(), dir.fd(), NAME)?;
            Ok(())
        };
        let result = write();
        if result.is_err() {
            let _ = unlinkat(dir.fd(), temp.as_str(), AtFlags::empty());
        }
        result
    }
}

impl HarnessRepo {
    pub(crate) fn omissions_path(&self) -> std::path::PathBuf {
        self.path().join(NAME)
    }

    pub(crate) fn refresh_omissions(&self) -> io::Result<()> {
        *self
            .omissions
            .lock()
            .map_err(|_| io::Error::other("reading omissions interrupted"))? = None;
        Ok(())
    }

    pub(crate) fn remember_omissions(
        &self,
        omissions: &BTreeMap<std::path::PathBuf, Omission>,
    ) -> io::Result<()> {
        let dir = self.private_dir()?;
        let mut current = self
            .omissions
            .lock()
            .map_err(|_| io::Error::other("saving omissions interrupted"))?;
        let mut set = Omissions::read(dir)?;
        let old_len = set.0.len();
        for (path, reason) in omissions {
            if !matches!(reason, Omission::LandingStage | Omission::GitMetadata) {
                set.0.insert(key(path, false));
                for parent in path
                    .ancestors()
                    .skip(1)
                    .take_while(|p| !p.as_os_str().is_empty())
                {
                    set.0.insert(key(parent, true));
                }
            }
        }
        if old_len != set.0.len() {
            set.save(dir)?;
        }
        *current = Some(set);
        Ok(())
    }

    /// An omission seen in any earlier private snapshot stands for its
    /// entire subtree. Check before displaying a saved diff as well.
    pub fn excluded(&self, path: &Path) -> Result<bool, crate::GitError> {
        Ok(self.omitted(path, false)?)
    }

    /// A directory may contain both an omitted entry and a visible sibling.
    /// Only block that entire directory if an ancestor or the directory
    /// itself was omitted.
    pub(crate) fn omitted(&self, path: &Path, is_dir: bool) -> io::Result<bool> {
        if self.git.pinned.is_none() {
            return Ok(false);
        }
        let mut current = self
            .omissions
            .lock()
            .map_err(|_| io::Error::other("reading omissions interrupted"))?;
        let set = match &*current {
            Some(set) => set,
            None => current.insert(Omissions::read(self.private_dir()?)?),
        };
        Ok(!set.0.is_empty()
            && ((!is_dir && set.0.contains(&key(path, true)))
                || path.ancestors().any(|p| set.0.contains(&key(p, false)))))
    }
}
