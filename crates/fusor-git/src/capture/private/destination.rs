//! A destination can be new, even beneath a directory absent from the
//! snapshot. Tasks and landings share one checker per plan. Replay the
//! rule reads at publication and retain the identities for a landing.
use super::*;

fn refused() -> io::Error {
    io::Error::other("a destination is excluded or inside a nested repository")
}

fn git_rule(
    path: &Path,
    rules: &IgnoreSources,
    scanner: &Scanner,
    committed: bool,
) -> Result<Option<Vec<u8>>, CaptureError> {
    let cap = rules_cap(Caps::default());
    if committed {
        return Ok(super::super::read_rules_file(path, cap)?);
    }
    let source = if rules
        .info_exclude
        .iter()
        .any(|e| e.parent() == path.parent())
    {
        RuleSource::GitInfo
    } else {
        RuleSource::PersonalGit
    };
    external(path, cap, scanner, source)
}

pub(crate) struct Destinations<'a> {
    repo: &'a HarnessRepo,
    root: &'a Path,
    scanner: &'a Scanner,
    committed: Option<&'a crate::UserRepo>,
    rules: Generation,
    attributes: Option<Attributes>,
    external: BTreeMap<PathBuf, Option<Vec<u8>>>,
    checks: BTreeMap<PathBuf, DirectoryRules>,
    remaining: usize,
}

impl<'a> Destinations<'a> {
    pub(crate) fn new(
        repo: &'a HarnessRepo,
        root: &'a Path,
        rules: &IgnoreSources,
        attrs: &[PathBuf],
        scanner: &'a Scanner,
        committed: Option<&'a crate::UserRepo>,
    ) -> Result<Self, CaptureError> {
        #[cfg(any(test, feature = "test-util"))]
        crate::land::CHECKERS.with(|n| n.set(n.get() + 1));
        let mut external = BTreeMap::new();
        let mut read = |p: &Path| {
            let data = git_rule(p, rules, scanner, committed.is_some())?;
            external.insert(p.to_owned(), data.clone());
            Ok(data)
        };
        let ignore = Ignore::with_reader(root, rules, &mut read)?;
        let mut attributes = None;
        for (i, file) in attrs.iter().enumerate() {
            if let Some(data) = read(file)? {
                let info = i == 0 && !rules.info_exclude.is_empty();
                Attributes::get(&mut attributes, repo, scanner, rules.ignorecase, &data)?
                    .external(info, &data)?;
            }
        }
        Ok(Self {
            repo,
            root,
            scanner,
            committed,
            attributes,
            external,
            rules: Generation {
                sources: rules.clone(),
                digests: BTreeMap::new(),
                ignore,
                local: BTreeMap::new(),
                saved: Default::default(),
            },
            checks: BTreeMap::new(),
            remaining: Caps::default().entries as usize,
        })
    }

    fn load(&mut self, dir: &Dir, parent: &Path, depth: usize) -> Result<(), CaptureError> {
        #[cfg(any(test, feature = "test-util"))]
        crate::land::RULE_DIRECTORIES.with(|n| n.set(n.get() + 1));
        let names = dir.names(self.remaining)?;
        self.remaining = self
            .remaining
            .checked_sub(names.len())
            .ok_or_else(refused)?;
        if depth > 0 && (nested(dir)? || names.iter().any(|n| metadata_name(n))) {
            return Err(refused().into());
        }
        let mut check = DirectoryRules::new(dir, parent, depth, &names)?;
        let caps = Caps::default();
        let mut aliases = AliasBudget::new(caps);
        let mut has_attrs = false;
        for name in &names {
            let attr = match fold::rules_fold_bytes(name).as_str() {
                ".gitignore" => false,
                ".gitattributes" => true,
                _ => continue,
            };
            let st = dir.lstat(name)?;
            if st.kind != Kind::File
                || st.size > rules_cap(caps)
                || dir.crosses_mount(name, dir.stat()?.dev, &st)?
            {
                return Err(refused().into());
            }
            if !attr && name != b".gitignore" {
                aliases.charge(st.size).map_err(io::Error::other)?;
            }
            let data = read_rule(dir, name, &st)?;
            check.record(name, st, Some(&data));
            if attr {
                if has_attrs {
                    return Err(refused().into());
                }
                has_attrs = true;
                Attributes::get(
                    &mut self.attributes,
                    self.repo,
                    self.scanner,
                    self.rules.sources.ignorecase,
                    &data,
                )?
                .add(&parent.join(".gitattributes"), &data)?;
            } else {
                let mut builder = self.rules.ignore.builder(&self.root.join(parent));
                add_rules(&mut builder, &data, name == b".gitignore");
                self.rules
                    .local
                    .entry(parent.to_owned())
                    .or_default()
                    .push(builder.build().map_err(io::Error::other)?);
            }
        }
        self.checks.insert(parent.to_owned(), check);
        Ok(())
    }

    /// Each existing parent is opened without following links. Load its
    /// rules once, even when a task generates many files there.
    fn parents(&mut self, path: &Path) -> Result<(), CaptureError> {
        let parent = path.parent().ok_or_else(refused)?;
        if self.checks.contains_key(parent) {
            return Ok(());
        }
        let mut dir = Dir::open_root(self.root)?;
        let dev = dir.stat()?.dev;
        let mut at = PathBuf::new();
        if !self.checks.contains_key(&at) {
            self.load(&dir, &at, 0)?;
        }
        for (i, part) in parent.components().enumerate() {
            let std::path::Component::Normal(name) = part else {
                return Err(refused().into());
            };
            at.push(name);
            let name = name.as_bytes();
            let stat = match dir.lstat(name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                result => result?,
            };
            if dir.crosses_mount(name, dev, &stat)? {
                return Err(refused().into());
            }
            // A verified deletion may leave room for a directory.
            if stat.kind == Kind::File {
                break;
            }
            if stat.kind != Kind::Dir {
                return Err(refused().into());
            }
            dir = dir.open_dir(name)?;
            if !dir.stat()?.same_file(&stat) {
                return Err(refused().into());
            }
            if !self.checks.contains_key(&at) {
                self.load(&dir, &at, i + 1)?;
            }
        }
        Ok(())
    }

    pub(crate) fn excludes(&mut self, path: &Path) -> Result<bool, CaptureError> {
        if self.committed.is_none()
            && (path.components().any(|p| {
                let raw = p.as_os_str().as_bytes();
                metadata_name(raw) || SECRET_DIRS.contains(&fold::fold_bytes(raw).as_str())
            }) || is_secret_name(path)
                || sensitive(self.scanner, path.as_os_str().as_bytes()))
        {
            return Ok(true);
        }
        self.parents(path)?;
        if let Some(attrs) = &mut self.attributes
            && attrs.converts(path)?
        {
            return Ok(true);
        }
        let ignored = path
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty())
            .any(|p| self.rules.ignored(p, p != path));
        if ignored && let Some(user) = self.committed {
            // Only a committed checkout can have tracked ignored files.
            return Ok(self.repo.ls_tree_paths(&user.head()?, &[path])?.is_empty());
        }
        Ok(ignored)
    }

    pub(crate) fn validate(&mut self) -> Result<(), CaptureError> {
        for (file, expected) in &self.external {
            if git_rule(
                file,
                &self.rules.sources,
                self.scanner,
                self.committed.is_some(),
            )? != *expected
            {
                return Err(changed());
            }
        }
        // Path order puts each directory immediately before its subtree.
        super::super::rules::validate(
            &Dir::open_root(self.root)?,
            self.checks.values(),
            Caps::default(),
            &mut || Ok(()),
        )
    }

    pub(crate) fn checked(mut self) -> Result<CheckedRules, CaptureError> {
        let mut checked = CheckedRules::default();
        for file in self.external.keys() {
            checked.watch(file.clone())?;
        }
        self.validate()?;
        checked.directories = self.checks;
        Ok(checked)
    }
}

/// Inputs to the plan's decisions. Only changes here require rebuilding
/// the destination checker. File bytes and parent identities are still
/// checked at every actual write.
#[derive(Default)]
pub(crate) struct CheckedRules {
    directories: BTreeMap<PathBuf, DirectoryRules>,
    external: BTreeMap<PathBuf, Option<WatchedFile>>,
}

#[derive(PartialEq)]
struct WatchedFile {
    entry: Stamp,
    target: Option<Stamp>,
}

#[derive(PartialEq)]
struct Stamp {
    dev: u64,
    ino: u64,
    ctime: (i64, i64),
    mtime: (i64, i64),
    len: u64,
}

impl From<std::fs::Metadata> for Stamp {
    fn from(info: std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: info.dev(),
            ino: info.ino(),
            ctime: (info.ctime(), info.ctime_nsec()),
            mtime: (info.mtime(), info.mtime_nsec()),
            len: info.len(),
        }
    }
}

/// A new dangling link must invalidate an absent source. For a live link
/// watch edits to the file it selects as well as replacement of the link.
fn metadata(path: &Path) -> io::Result<Option<WatchedFile>> {
    let entry = match path.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let target = if entry.is_symlink() {
        match path.metadata() {
            Ok(info) => Some(info.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    Ok(Some(WatchedFile {
        entry: entry.into(),
        target,
    }))
}

impl CheckedRules {
    pub(crate) fn watch(&mut self, path: PathBuf) -> io::Result<()> {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.external.entry(path) {
            let stamp = metadata(entry.key())?;
            entry.insert(stamp);
        }
        Ok(())
    }

    /// For a file used as both config and rules, keep the stamp from
    /// before either read. Check each distinct path once per write.
    pub(crate) fn include_inputs(&mut self, earlier: Self) {
        self.external.extend(earlier.external);
    }

    pub(crate) fn unchanged(&self) -> io::Result<bool> {
        for (path, original) in &self.external {
            if *original != metadata(path)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn parent_unchanged(&self, dir: &Dir, path: &Path) -> io::Result<bool> {
        if !path.as_os_str().is_empty() && nested(dir)? {
            return Err(refused());
        }
        if let Some(check) = self.directories.get(path) {
            return check.unchanged(dir);
        }
        // A newly appeared parent might introduce its own rules.
        Ok(false)
    }

    pub(crate) fn wrote(&mut self, dir: &Dir, parent: &Path, name: &[u8]) -> io::Result<()> {
        if let Some(check) = self.directories.get_mut(parent) {
            check.wrote(dir, name)?;
        }
        Ok(())
    }

    pub(crate) fn created(&mut self, dir: &Dir, path: PathBuf) -> io::Result<()> {
        let check = DirectoryRules::new(dir, &path, path.components().count(), &[])?;
        if dir.names(0)?.is_empty() {
            self.directories.insert(path, check);
        }
        Ok(())
    }
}
