//! A read-only filesystem over a commit's tree in the harness repo, so a sidekick's
//! instruction files load from its base commit, never from `work/` (Ruling 65).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use fusor_config::{MAX_INSTRUCTION_BYTES, NotBounded, ReadFs, StdFs};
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
    /// The declarations of its skills, by path, once one of them was read.
    skills: OnceLock<BTreeMap<PathBuf, Vec<u8>>>,
}

/// The most bytes of skills that are read ahead and kept.
const SKILLS_AHEAD: u64 = 16 * 1024 * 1024;

/// Whether `rel` is a `.claude/skills/<name>/SKILL.md` or a `.fusor` one, at any depth.
fn is_skill(rel: &Path) -> bool {
    let mut up = rel.components().rev().map(|c| c.as_os_str());
    up.next() == Some("SKILL.md".as_ref())
        && up.next().is_some()
        && up.next() == Some("skills".as_ref())
        && up
            .next()
            .is_some_and(|dir| dir == ".claude" || dir == ".fusor")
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
            skills: OnceLock::new(),
        })
    }

    /// Two Git processes read all the skills, since a task looks at the header of each: one
    /// for the sizes, one for those that fit. Any other has a read of its own.
    fn read_skills(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let found = self.files.iter().filter(|(p, _)| is_skill(p));
        let (paths, shas): (Vec<_>, Vec<_>) = found.unzip();
        let sizes = self.harness.blob_sizes(&shas).unwrap_or_default();
        let mut left = SKILLS_AHEAD;
        let fits = paths.into_iter().zip(shas).zip(sizes).filter(|(_, size)| {
            let fits = *size <= (MAX_INSTRUCTION_BYTES as u64).min(left);
            left -= if fits { *size } else { 0 };
            fits
        });
        let (paths, shas): (Vec<_>, Vec<_>) = fits.map(|(file, _)| file).unzip();
        let blobs = self.harness.read_blobs(&shas).unwrap_or_default();
        paths.into_iter().cloned().zip(blobs).collect()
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
        let rel = self.rel(p).ok_or_else(|| not_found(p))?;
        let sha = self.files.get(&rel).ok_or_else(|| not_found(p))?;
        if is_skill(&rel)
            && let Some(bytes) = self.skills.get_or_init(|| self.read_skills()).get(&rel)
        {
            return Ok(bytes.clone());
        }
        self.harness.read_blob(sha).map_err(io::Error::other)
    }

    /// Checks the size before Git writes the file out.
    fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
        let sha = self.rel(p).and_then(|rel| self.files.get(&rel));
        let sha = sha.ok_or_else(|| not_found(p))?;
        let known = self.skills.get().and_then(|s| s.get(&self.rel(p)?));
        let size = match known {
            Some(bytes) => bytes.len() as u64,
            None => self.harness.blob_size(sha).map_err(io::Error::other)?,
        };
        if size > cap {
            return Err(io::Error::other(NotBounded::TooLarge(cap)));
        }
        self.read(p)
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

    /// The tree lists no links.
    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        self.canonicalize(p).map(|_| None)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.rel(p).is_some_and(|r| self.is_tree_dir(&r))
    }
}

/// What a private task's skills are read through: the project from its base commit, and the
/// person's own files where they are.
pub(crate) struct TaskFs {
    work: PathBuf,
    base: Arc<dyn ReadFs + Send + Sync>,
    live: StdFs,
}

impl TaskFs {
    pub(crate) fn new(work: &Path, base: Arc<dyn ReadFs + Send + Sync>, live: StdFs) -> Self {
        let work = work.to_owned();
        Self { work, base, live }
    }

    fn at(&self, p: &Path) -> &dyn ReadFs {
        if p.starts_with(&self.work) {
            self.base.as_ref()
        } else {
            &self.live
        }
    }
}

impl ReadFs for TaskFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.at(p).read(p)
    }

    fn open_bounded(&self, p: &Path, cap: u64) -> io::Result<Box<dyn io::Read>> {
        self.at(p).open_bounded(p, cap)
    }

    fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
        self.at(p).read_bounded(p, cap)
    }

    fn exists(&self, p: &Path) -> bool {
        self.at(p).exists(p)
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.at(p).read_dir(p)
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.at(p).canonicalize(p)
    }

    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        self.at(p).read_link(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.at(p).is_dir(p)
    }
}
