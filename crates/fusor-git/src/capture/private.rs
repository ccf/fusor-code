//! A private folder has no tracked paths. Always rebuild above the empty commit,
//! using the last tree only to reuse objects. Unlike task capture we cannot stream
//! a blob to Git and flag it afterwards: even an unreachable blob would leak it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use fusor_protocol::task::GitSha;
use fusor_secrets::Scanner;
use ignore::gitignore::Gitignore;
use sha2::{Digest, Sha256};

use super::{
    AliasBudget, CHUNK, Capture, CaptureError, DataRef, FileLine, Hasher, Ignore, MAX_DEPTH,
    MODE_EXEC, MODE_FILE, SecretScan, Stream, add_rules, check_capture_ref, fast_import_error,
    quoted_len, read_whole, rules_cap,
};
use crate::fusorignore::{self, SessionIgnore, Sources};
use crate::gitname::{self, GitName};
use crate::secret::{SECRET_DIRS, is_secret_name};
use crate::snapshot::{Omission, Progress};
use crate::user_repo::{CONVERSION_ATTRS, ConversionChecker};
use crate::walk::{self, Dir, Kind, Stat};
use crate::{Caps, GitError, HarnessRepo, IgnoreSources, LINE_OVERHEAD, fold};

/// Keep each set of Git ignores together, so a negation only applies to
/// patterns from the same walk. Retain matchers, not copies of rule files.
struct Generation {
    sources: IgnoreSources,
    digests: BTreeMap<PathBuf, [u8; 32]>,
    ignore: Ignore,
    local: BTreeMap<PathBuf, Vec<Gitignore>>,
}

impl Generation {
    fn ignored(&self, path: &Path, is_dir: bool) -> bool {
        let dirs = path
            .ancestors()
            .skip(1)
            .filter_map(|p| self.local.get(p))
            .flat_map(|rules| rules.iter().rev());
        self.ignore
            .ignored_with(path.as_os_str().as_bytes(), is_dir, dirs)
    }
}

/// SessionIgnore retains Fusor patterns. Also remember previous Git ignores
/// and paths withheld by conversion rules, even when the files disappear.
#[derive(Default)]
pub(crate) struct History {
    generations: Vec<Generation>,
    converted: BTreeSet<PathBuf>,
    previous: Option<GitSha>,
}

pub(crate) struct Request<'a> {
    pub repo: &'a HarnessRepo,
    pub root: &'a Path,
    pub base: &'a GitSha,
    pub reference: &'a str,
    pub ignore: &'a SessionIgnore,
    pub scanner: &'a Scanner,
    pub progress: &'a mut dyn FnMut(Progress) -> bool,
    pub omissions: &'a mut BTreeMap<PathBuf, Omission>,
    pub caps: Caps,
}

impl History {
    pub(crate) fn excluded(&self, path: &Path) -> bool {
        path.ancestors()
            .take_while(|p| !p.as_os_str().is_empty())
            .any(|p| {
                self.converted.contains(p)
                    || self.generations.iter().any(|g| g.ignored(p, p != path))
            })
    }

    pub(crate) fn capture(
        &mut self,
        request: &mut Request<'_>,
        root: &Dir,
        rules: &IgnoreSources,
        attrs: &[PathBuf],
        validate: impl FnOnce() -> Result<(), CaptureError>,
    ) -> Result<Capture, CaptureError> {
        let h = request.repo;
        check_capture_ref(request.reference)?;
        let cap = rules_cap(request.caps);
        let mut external_rules = BTreeMap::new();
        let mut read = |path: &Path| {
            if is_secret_name(path) || sensitive(request.scanner, path.as_os_str().as_bytes()) {
                return Err(io::Error::other("a Git rules path is sensitive").into());
            }
            let data = external(path, cap)?;
            external_rules.insert(path.to_owned(), data.clone());
            Ok(data)
        };
        let ignore = Ignore::with_reader(request.root, rules, &mut read)?;
        let mut attributes = None;
        for (i, path) in attrs.iter().enumerate() {
            if let Some(data) = read(path)? {
                let info = i == 0 && !rules.info_exclude.is_empty();
                Attributes::get(&mut attributes, request, rules.ignorecase, &data)?
                    .external(info, &data)?;
            }
        }
        let digests = external_rules
            .iter()
            .filter_map(|(p, data)| {
                data.as_ref()
                    .map(|bytes| (p.clone(), Sha256::digest(bytes).into()))
            })
            .collect();
        let mut generation = Generation {
            sources: rules.clone(),
            digests,
            ignore,
            local: BTreeMap::new(),
        };
        let previous = match &self.previous {
            Some(tree) => h.ls_tree(tree)?.into_iter().map(|e| e.sha).collect(),
            None => BTreeSet::new(),
        };
        // An unlinked file is the transaction boundary. No Git writer or partial
        // pack survives a failed walk. Only already scanned bytes reach the file.
        let mut spool = tempfile::tempfile_in(h.path())?;
        let mut out = io::BufWriter::new(&mut spool);
        let mut w = Walk {
            dev: root.stat()?.dev,
            rules: &mut generation,
            earlier: &self.generations,
            attributes,
            previous,
            converted: &mut self.converted,
            counts: Progress::default(),
            charged: 0,
            files: Vec::new(),
            stream: Stream::new(&mut out),
            request,
        };
        w.directory(root, Path::new(""), 0)?;
        let bytes_streamed = w.counts.bytes_streamed;
        w.stream.commit(
            w.request.reference,
            "fusor: folder snapshot\n",
            w.request.base,
            &[],
            &w.files,
        )?;
        drop(w);
        out.flush()?;
        drop(out);
        spool.rewind()?;
        validate()?;
        for (path, data) in external_rules {
            if external(&path, cap)? != data {
                return Err(io::Error::other("Git rules changed during snapshot").into());
            }
        }
        if !self
            .generations
            .iter()
            .any(|g| g.sources == generation.sources && g.digests == generation.digests)
        {
            self.generations.push(generation);
        }
        if h.resolve(request.reference)?.is_some() {
            return Err(GitError::Refused("a snapshot already uses this reference".into()).into());
        }
        let mut git = h.fast_import_process()?;
        let copy = io::copy(&mut spool, git.input());
        let finished = git.finish().map_err(fast_import_error);
        let result = (|| {
            finished?;
            copy?;
            let resolve = |rev: &str| {
                h.resolve(rev)?
                    .ok_or_else(|| GitError::Refused(format!("missing snapshot object {rev}")))
            };
            let commit = resolve(request.reference)?;
            let tree = resolve(&format!("{commit}^{{tree}}"))?;
            self.previous = Some(tree.clone());
            Ok(Capture {
                commit,
                tree,
                flags: Vec::new(),
                bytes_streamed,
            })
        })();
        if result.is_err() {
            let _ = h.unpin(request.reference);
        }
        result
    }
}

struct Walk<'a, 'b> {
    request: &'a mut Request<'b>,
    dev: u64,
    rules: &'a mut Generation,
    earlier: &'a [Generation],
    attributes: Option<Attributes>,
    previous: BTreeSet<GitSha>,
    converted: &'a mut BTreeSet<PathBuf>,
    counts: Progress,
    charged: u64,
    files: Vec<FileLine>,
    stream: Stream<'a>,
}

impl Walk<'_, '_> {
    fn report(&mut self) -> io::Result<()> {
        if !(self.request.progress)(self.counts) {
            return Err(io::Error::other("snapshot cancelled"));
        }
        Ok(())
    }

    fn charge(&mut self, path: &Path, amount: u64) -> Result<(), CaptureError> {
        self.charged = self.charged.saturating_add(amount);
        if self.charged > self.request.caps.total_streamed {
            return Err(CaptureError::TotalCap {
                path: if sensitive(self.request.scanner, path.as_os_str().as_bytes()) {
                    PathBuf::from("[sensitive path]")
                } else {
                    path.to_owned()
                },
                cap: self.request.caps.total_streamed,
            });
        }
        Ok(())
    }

    fn directory(&mut self, dir: &Dir, path: &Path, depth: usize) -> Result<(), CaptureError> {
        if depth > MAX_DEPTH {
            return Err(
                io::Error::other("directory nesting limit reached, try a smaller folder").into(),
            );
        }
        let start = dir.stat()?;
        let cap = self.request.caps.entries;
        let left = cap.saturating_sub(self.counts.entries);
        let names = dir.names_while(usize::try_from(left).unwrap_or(usize::MAX), || {
            self.counts.entries += 1;
            if self.counts.entries % 256 == 1 {
                self.report()?;
            }
            Ok(())
        })?;
        if self.counts.entries > cap {
            return Err(CaptureError::EntryCap { cap });
        }
        // Also catch aliases for .git, before touching any rules or other files.
        if depth > 0 && names.iter().any(|n| metadata_name(n)) {
            self.request
                .omissions
                .insert(path.to_owned(), Omission::NestedRepository);
            return Ok(());
        }
        let cap = rules_cap(self.request.caps);
        let mut aliases = AliasBudget::new(self.request.caps);
        let mut rules = Vec::new();
        let mut has_attrs = false;
        for name in &names {
            let attr = match fold::rules_fold_bytes(name).as_str() {
                ".gitignore" => false,
                ".gitattributes" => true,
                _ => continue,
            };
            let st = dir.lstat(name)?;
            if dir.crosses_mount(name, self.dev, &st)? || st.kind != Kind::File || st.size > cap {
                return Err(io::Error::other(format!(
                    "unsafe or oversized rules file {}",
                    path.join(OsStr::from_bytes(name)).display()
                ))
                .into());
            }
            let rule_path = path.join(OsStr::from_bytes(name));
            if sensitive(self.request.scanner, rule_path.as_os_str().as_bytes()) {
                return Err(io::Error::other("a rules path is sensitive").into());
            }
            if !attr && name != b".gitignore" {
                aliases.charge(st.size).map_err(io::Error::other)?;
            }
            let data = read_rule(dir, name, &st)?;
            rules.push((name, st));
            if attr {
                if has_attrs {
                    return Err(io::Error::other("ambiguous .gitattributes files").into());
                }
                has_attrs = true;
                let attrs = Attributes::get(
                    &mut self.attributes,
                    self.request,
                    self.rules.sources.ignorecase,
                    &data,
                )?;
                attrs.add(&path.join(".gitattributes"), &data)?;
            } else {
                let mut builder = self.rules.ignore.builder(&self.request.root.join(path));
                add_rules(&mut builder, &data, name == b".gitignore");
                self.rules
                    .digests
                    .insert(rule_path, Sha256::digest(&data).into());
                self.rules
                    .local
                    .entry(path.to_owned())
                    .or_default()
                    .push(builder.build().map_err(io::Error::other)?);
            }
        }
        for (i, name) in names.iter().enumerate() {
            if i % 256 == 255 {
                self.report()?;
            }
            let child = path.join(OsStr::from_bytes(name));
            self.charge(
                &child,
                quoted_len(child.as_os_str().as_bytes()) + LINE_OVERHEAD,
            )?;
            if let Some(why) = self.entry(dir, name, &child, depth)? {
                if why == Omission::Converted {
                    self.converted.insert(child.clone());
                }
                self.request.omissions.insert(child, why);
            }
        }
        if depth == 0 {
            self.report()?;
        }
        for (name, stat) in rules {
            if !stat.unchanged(&dir.lstat(name)?) {
                return Err(io::Error::other("rules changed during snapshot").into());
            }
        }
        if !start.unchanged(&dir.stat()?) {
            return Err(io::Error::other("folder changed during snapshot").into());
        }
        Ok(())
    }

    fn entry(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &Path,
        depth: usize,
    ) -> Result<Option<Omission>, CaptureError> {
        if metadata_name(name) {
            return Ok(Some(Omission::GitMetadata));
        }
        let raw = path.as_os_str().as_bytes();
        if is_secret_name(path)
            || SECRET_DIRS.contains(&fold::fold_bytes(name).as_str())
            || sensitive(self.request.scanner, raw)
        {
            return Ok(Some(Omission::SecretName));
        }
        let st = dir.lstat(name)?;
        let is_dir = st.kind == Kind::Dir;
        if depth == 0 && is_dir && name.starts_with(b".fusor-") && name.ends_with(b".stage") {
            return Ok(Some(Omission::LandingStage));
        }
        if self.converted.contains(path)
            || self.request.ignore.matches_as_written(path, is_dir)
            || self.rules.ignored(path, is_dir)
            || self.earlier.iter().any(|g| g.ignored(path, is_dir))
        {
            return Ok(Some(Omission::Ignored));
        }
        if dir.crosses_mount(name, self.dev, &st)? {
            return Ok(Some(Omission::Mount));
        }
        match st.kind {
            Kind::Symlink => Ok(Some(Omission::Link)),
            Kind::Other => Ok(Some(Omission::SpecialFile)),
            Kind::Dir => {
                let sub = dir.open_dir(name)?;
                if !st.same_file(&sub.stat()?) {
                    return Err(io::Error::other("directory changed during snapshot").into());
                }
                if nested(&sub)? {
                    return Ok(Some(Omission::NestedRepository));
                }
                self.directory(&sub, path, depth + 1)?;
                Ok(None)
            }
            Kind::File if st.size > self.request.caps.per_file => Ok(Some(Omission::Oversize)),
            Kind::File => {
                if let Some(attrs) = &mut self.attributes
                    && attrs.converts(path)?
                {
                    return Ok(Some(Omission::Converted));
                }
                self.file(dir, name, path, &st)
            }
        }
    }

    fn file(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &Path,
        st: &Stat,
    ) -> Result<Option<Omission>, CaptureError> {
        use std::io::Read;
        let mut f = dir.open_file(name)?;
        if !st.unchanged(&walk::fstat(&f)?) {
            return Err(changed());
        }
        // One bounded buffer, scanned and hashed as it fills. A second read
        // could send Git different bytes from the ones the scanner approved.
        let mut bytes = vec![0; usize::try_from(st.size).map_err(io::Error::other)?];
        let mut scan = SecretScan::new(Some(self.request.scanner));
        let mut hasher = Hasher::blob(self.request.repo.hash_object_format(), st.size);
        for chunk in bytes.chunks_mut(CHUNK) {
            f.read_exact(chunk)?;
            scan.push(chunk);
            hasher.update(chunk);
            self.counts.bytes_read += chunk.len() as u64;
            if chunk.len() == CHUNK {
                self.report()?;
            }
        }
        if f.read(&mut [0])? != 0 || !st.unchanged(&walk::fstat(&f)?) {
            return Err(changed());
        }
        if scan.finish().is_some() {
            return Ok(Some(Omission::SecretContent));
        }
        let sha = GitSha::parse(&hasher.finish()).map_err(io::Error::other)?;
        let data = if self.previous.contains(&sha) {
            DataRef::Object(sha)
        } else {
            self.charge(path, st.size + LINE_OVERHEAD)?;
            let mark = self.stream.begin_blob(st.size)?;
            self.stream.payload(&bytes)?;
            self.stream.end_blob()?;
            self.counts.bytes_streamed += st.size;
            DataRef::Mark(mark)
        };
        self.files.push(FileLine {
            mode: if st.owner_exec { MODE_EXEC } else { MODE_FILE },
            data,
            path: path.as_os_str().as_bytes().to_owned(),
        });
        Ok(None)
    }
}

fn metadata_name(name: &[u8]) -> bool {
    matches!(gitname::classify(name), GitName::Exact | GitName::Variant)
}

// Probe the usual markers before listing. A million files in a nested
// checkout must not spend the parent folder's entry budget.
fn nested(dir: &Dir) -> io::Result<bool> {
    let exists = |name: &[u8]| match dir.lstat(name) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    Ok(exists(b".git")? || (exists(b"HEAD")? && exists(b"objects")? && exists(b"refs")?))
}

/// Read the folder's exclusions relative to the same open root as the walk.
/// The caller compares the sources again before publishing the result.
pub(crate) fn exclusions(root: &Dir, storage: &Path) -> Result<Sources, CaptureError> {
    let cap = fusorignore::MAX_FILE_BYTES;
    let name = fusorignore::REPO_FILE.as_bytes();
    let repo = match root.lstat(name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(st)
            if st.kind == Kind::File
                && st.size <= cap
                && !root.crosses_mount(name, root.stat()?.dev, &st)? =>
        {
            Some(read_rule(root, name, &st)?)
        }
        Ok(_) => return Err(io::Error::other("unsafe or oversized .fusorignore").into()),
    };
    let user = external(&storage.join(fusorignore::USER_FILE), cap)?;
    Ok(Sources { user, repo })
}

fn changed() -> CaptureError {
    io::Error::other("file changed during snapshot").into()
}

fn sensitive(scanner: &Scanner, data: &[u8]) -> bool {
    let mut scan = SecretScan::new(Some(scanner));
    scan.push(data);
    scan.finish().is_some()
}

fn read_rule(dir: &Dir, name: &[u8], stat: &Stat) -> Result<Vec<u8>, CaptureError> {
    let f = dir.open_file(name)?;
    if !stat.unchanged(&walk::fstat(&f)?) {
        return Err(changed());
    }
    let data = read_whole(&f, stat.size)?;
    if !stat.unchanged(&walk::fstat(&f)?) {
        return Err(changed());
    }
    Ok(data)
}

/// A configured rules path is untrusted too. Refuse links in the entire
/// chain and distinguish absence from an inaccessible or unsafe source.
fn external(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, CaptureError> {
    let file = path
        .file_name()
        .ok_or_else(|| io::Error::other("invalid Git rules path"))?;
    let mut dir = Dir::open_root(Path::new("/"))?;
    let parent = path
        .parent()
        .and_then(|p| p.strip_prefix("/").ok())
        .ok_or_else(|| io::Error::other("relative Git rules path"))?;
    for name in parent.components() {
        dir = match dir.open_dir(name.as_os_str().as_bytes()) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
    }
    let st = match dir.lstat(file.as_bytes()) {
        Ok(st) => st,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if st.kind != Kind::File || st.size > cap {
        return Err(io::Error::other(format!(
            "unsafe or oversized Git rules file {}",
            path.display()
        ))
        .into());
    }
    Ok(Some(read_rule(&dir, file.as_bytes(), &st)?))
}

/// Evaluate attributes as data with Git's own matcher, including macros,
/// quoted patterns and normal precedence. Give it only a disposable bare repo
/// containing scanned rules. No work tree, user index, hooks or filters.
struct Attributes {
    checker: Option<ConversionChecker>,
    repo: HarnessRepo,
    tip: GitSha,
    _temp: tempfile::TempDir,
}

impl Attributes {
    fn get<'a>(
        slot: &'a mut Option<Self>,
        req: &Request<'_>,
        ignorecase: bool,
        data: &[u8],
    ) -> Result<&'a mut Self, CaptureError> {
        if sensitive(req.scanner, data) {
            return Err(io::Error::other("cannot safely store sensitive attribute rules").into());
        }
        if let Some(attrs) = slot {
            return Ok(attrs);
        }
        let (temp, repo, tip) = req.repo.rules_scratch()?;
        // `git init` probes the storage filesystem, which may fold names
        // differently from the project.
        repo.git().run_str(&[
            "config",
            "core.ignorecase",
            if ignorecase { "true" } else { "false" },
        ])?;
        Ok(slot.insert(Self {
            checker: None,
            repo,
            tip,
            _temp: temp,
        }))
    }

    fn external(&self, info: bool, data: &[u8]) -> io::Result<()> {
        let mut path = self.repo.path().to_owned();
        if info {
            path.push("info");
            fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&path)?;
        }
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path.join("attributes"))?
            .write_all(data)
    }

    fn add(&mut self, path: &Path, bytes: &[u8]) -> Result<(), GitError> {
        self.checker = None;
        let mut proc = self.repo.fast_import_process()?;
        let mut stream = Stream::new(proc.input());
        let mark = stream.begin_blob(bytes.len() as u64)?;
        stream.payload(bytes)?;
        stream.end_blob()?;
        let file = FileLine {
            mode: MODE_FILE,
            data: DataRef::Mark(mark),
            path: path.as_os_str().as_bytes().to_vec(),
        };
        let reference = "refs/fusor/rules";
        stream.commit(reference, "attributes\n", &self.tip, &[], &[file])?;
        proc.finish()?;
        self.tip = self
            .repo
            .resolve(reference)?
            .ok_or_else(|| GitError::Refused("missing attribute rules".into()))?;
        Ok(())
    }

    fn converts(&mut self, path: &Path) -> Result<bool, GitError> {
        let checker = match &mut self.checker {
            Some(c) => c,
            slot => slot.insert(ConversionChecker {
                attrs: self.repo.git().attr_checker(
                    &CONVERSION_ATTRS,
                    &self.tip,
                    &self.repo.path().join("attributes"),
                )?,
            }),
        };
        Ok(checker.check(path)?.is_some())
    }
}
