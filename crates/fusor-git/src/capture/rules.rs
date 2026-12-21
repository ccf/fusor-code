//! Rules can change after we leave a directory. Keep a bounded description
//! of the walk until publication, never an open descriptor per directory.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{Caps, CaptureError, Dir, Kind, Stat, fold, read_whole, rule_digest, walk};

fn is_rule(name: &[u8]) -> bool {
    matches!(
        fold::rules_fold_bytes(name).as_str(),
        ".gitignore" | ".gitattributes"
    )
}

fn changed(path: &Path) -> io::Error {
    io::Error::other(format!(
        "Git rules file {} changed during capture",
        path.display()
    ))
}

struct RuleFile {
    name: Vec<u8>,
    stat: Stat,
    // The committed walk can ignore a link or a non-file alias. Check
    // that it hasn't been replaced by a file without following the link.
    digest: Option<[u8; 32]>,
}

impl RuleFile {
    fn matches(&self, dir: &Dir, dev: u64) -> io::Result<bool> {
        let now = dir.lstat(&self.name)?;
        let Some(digest) = self.digest else {
            return Ok(self.stat.same_file(&now));
        };
        if !self.stat.unchanged(&now) || dir.crosses_mount(&self.name, dev, &now)? {
            return Ok(false);
        }
        let f = dir.open_file(&self.name)?;
        if !self.stat.unchanged(&walk::fstat(&f)?) {
            return Ok(false);
        }
        // Identity alone misses same-size rewrites on coarse filesystems.
        // The original read already checked the file and alias caps.
        let bytes = read_whole(&f, self.stat.size)?;
        Ok(rule_digest(&bytes) == digest
            && self.stat.unchanged(&walk::fstat(&f)?)
            && self.stat.unchanged(&dir.lstat(&self.name)?))
    }
}

/// Names include aliases even where only some of the files supply rules.
/// A missing name matters too: a new rule can hide a previously visible file.
pub(super) struct DirectoryRules {
    depth: usize,
    name: OsString,
    directory: Stat,
    names: Vec<Vec<u8>>,
    files: Vec<RuleFile>,
}

impl DirectoryRules {
    pub(super) fn new(dir: &Dir, path: &Path, depth: usize, names: &[Vec<u8>]) -> io::Result<Self> {
        let stat = dir.stat()?;
        Ok(Self {
            depth,
            name: path.file_name().unwrap_or_default().to_owned(),
            directory: stat,
            names: names.iter().filter(|n| is_rule(n)).cloned().collect(),
            files: Vec::new(),
        })
    }

    pub(super) fn record(&mut self, name: &[u8], stat: Stat, data: Option<&[u8]>) {
        self.files.push(RuleFile {
            name: name.to_owned(),
            stat,
            digest: data.map(rule_digest),
        });
    }

    /// Account for an expected directory edit. A write of a rule (including
    /// an alias) must still invalidate the checks for subsequent writes.
    pub(super) fn wrote(&mut self, dir: &Dir, name: &[u8]) -> io::Result<()> {
        if !is_rule(name) {
            self.directory = dir.stat()?;
        }
        Ok(())
    }

    /// The landing has already checked all the names, including aliases.
    /// Re-stat just the directory and rule files between writes.
    pub(super) fn unchanged(&self, dir: &Dir) -> io::Result<bool> {
        let now = dir.stat()?;
        if !now.same_file(&self.directory) {
            return Err(io::Error::other("directory replaced"));
        }
        if !now.unchanged(&self.directory) {
            return Ok(false);
        }
        for file in &self.files {
            match dir.lstat(&file.name) {
                Ok(st) if file.stat.unchanged(&st) => {}
                Ok(_) => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        for name in [b".gitignore".as_slice(), b".gitattributes"] {
            match dir.lstat(name) {
                Ok(st) if self.files.iter().any(|f| f.stat.same_file(&st)) => {}
                Ok(_) => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    fn verify(
        &self,
        dir: &Dir,
        path: &Path,
        remaining: &mut u64,
        poll: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let current = dir.stat()?;
        if !current.same_file(&self.directory) {
            return Err(io::Error::other("directory replaced"));
        }
        let mut listed = 0usize;
        let entries = dir.names_while(usize::try_from(*remaining).unwrap_or(usize::MAX), || {
            listed += 1;
            if listed.is_multiple_of(256) {
                poll()?;
            }
            Ok(())
        })?;
        *remaining = remaining
            .checked_sub(entries.len() as u64)
            .ok_or_else(|| io::Error::other("entry limit exceeded, try a smaller folder"))?;
        let mut expected = self.names.iter();
        for (i, name) in entries.iter().enumerate() {
            if i % 256 == 255 {
                poll()?;
            }
            if !is_rule(name) {
                continue;
            }
            let old = expected.next();
            if old != Some(name) {
                let changed_name = old.unwrap_or(name);
                return Err(changed(&path.join(OsStr::from_bytes(changed_name))));
            }
        }
        if let Some(missing) = expected.next() {
            return Err(changed(&path.join(OsStr::from_bytes(missing))));
        }
        for (i, rule) in self.files.iter().enumerate() {
            if i % 256 == 255 {
                poll()?;
            }
            let file = path.join(OsStr::from_bytes(&rule.name));
            if !rule
                .matches(dir, current.dev)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.display())))?
            {
                return Err(changed(&file));
            }
        }
        Ok(())
    }
}

/// The walk records directories in preorder. Replay that order from the
/// original root with no-follow opens and at most the original depth of fds.
/// Re-list only visited directories, under the same total entry limit.
pub(super) fn validate<'a>(
    root: &Dir,
    checks: impl IntoIterator<Item = &'a DirectoryRules>,
    caps: Caps,
    poll: &mut dyn FnMut() -> io::Result<()>,
) -> Result<(), CaptureError> {
    let mut remaining = caps.entries;
    let mut stack: Vec<Dir> = Vec::new();
    let mut path = PathBuf::from(".");
    for check in checks {
        poll()?;
        if check.depth > 0 {
            while stack.len() >= check.depth {
                stack.pop();
                path.pop();
            }
            path.push(&check.name);
            let parent = stack.last().unwrap_or(root);
            let name = check.name.as_bytes();
            let context = |e: io::Error| {
                io::Error::new(
                    e.kind(),
                    format!("cannot recheck Git rules under {}: {e}", path.display()),
                )
            };
            let stat = parent.lstat(name).map_err(context)?;
            if stat.kind != Kind::Dir
                || parent
                    .crosses_mount(name, check.directory.dev, &stat)
                    .map_err(context)?
            {
                return Err(context(io::Error::other("directory replaced")).into());
            }
            stack.push(parent.open_dir(name).map_err(context)?);
        }
        check
            .verify(stack.last().unwrap_or(root), &path, &mut remaining, poll)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::Interrupted {
                    return e;
                }
                io::Error::new(
                    e.kind(),
                    format!("cannot verify Git rules in {}: {e}", path.display()),
                )
            })?;
    }
    Ok(())
}
