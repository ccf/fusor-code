//! A read-only filesystem over a commit's tree in the harness repo, so a sidekick's
//! instruction files load from its base commit, never from `work/` (Ruling 65).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use fusor_config::ReadFs;
use fusor_git::{GitError, HarnessRepo};
use fusor_protocol::task::GitSha;

/// [`ReadFs`] over the tree of `base`, seen as if it were checked out at `work`. A path under
/// `work` maps to the same path in the tree; every other path, and every tree entry that is
/// not a regular file (a link or a gitlink), does not exist. Nothing is ever read from disk.
pub struct BaseTreeFs {
    harness: Arc<HarnessRepo>,
    work: PathBuf,
    files: BTreeMap<PathBuf, GitSha>,
    dirs: BTreeSet<PathBuf>,
}

impl BaseTreeFs {
    /// Lists `base`'s tree once; reads blobs on demand.
    pub fn new(harness: Arc<HarnessRepo>, base: &GitSha, work: &Path) -> Result<Self, GitError> {
        let mut files = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        for e in harness.ls_tree(base)? {
            if e.kind != "blob" || e.mode & 0o170000 != 0o100000 {
                continue;
            }
            for a in e.path.ancestors().skip(1) {
                if !a.as_os_str().is_empty() {
                    dirs.insert(a.to_path_buf());
                }
            }
            files.insert(e.path, e.sha);
        }
        Ok(BaseTreeFs {
            harness,
            work: work.to_path_buf(),
            files,
            dirs,
        })
    }

    /// `p` as a tree path, if it lies under `work`: `..` and `.` are resolved lexically, and
    /// anything that leaves `work` is outside.
    fn rel(&self, p: &Path) -> Option<PathBuf> {
        let rest = p.strip_prefix(&self.work).ok()?;
        let mut out = PathBuf::new();
        for c in rest.components() {
            match c {
                Component::Normal(n) => out.push(n),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !out.pop() {
                        return None;
                    }
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        Some(out)
    }

    fn is_tree_dir(&self, rel: &Path) -> bool {
        rel.as_os_str().is_empty() || self.dirs.contains(rel)
    }
}

fn not_found(p: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not in the base commit", p.display()),
    )
}

impl ReadFs for BaseTreeFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        let sha = self
            .rel(p)
            .and_then(|r| self.files.get(&r))
            .ok_or_else(|| not_found(p))?;
        self.harness.read_blob(sha).map_err(io::Error::other)
    }

    fn exists(&self, p: &Path) -> bool {
        self.rel(p)
            .is_some_and(|r| self.files.contains_key(&r) || self.is_tree_dir(&r))
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        let rel = self
            .rel(p)
            .filter(|r| self.is_tree_dir(r))
            .ok_or_else(|| not_found(p))?;
        let child = |q: &PathBuf| q.parent().is_some_and(|d| d == rel);
        Ok(self
            .files
            .keys()
            .chain(self.dirs.iter())
            .filter(|q| child(q))
            .map(|q| self.work.join(q))
            .collect())
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        match self.rel(p) {
            Some(r) if self.files.contains_key(&r) || self.is_tree_dir(&r) => Ok(self.work.join(r)),
            _ => Err(not_found(p)),
        }
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.rel(p).is_some_and(|r| self.is_tree_dir(&r))
    }
}
