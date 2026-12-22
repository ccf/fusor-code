//! A private folder has no tracked paths. Always rebuild above the empty commit,
//! using the last tree only to reuse objects. Unlike task capture we cannot stream
//! a blob to Git and flag it afterwards: even an unreachable blob would leak it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use fusor_protocol::task::GitSha;
use fusor_secrets::Scanner;
use ignore::gitignore::Gitignore;
use sha2::{Digest, Sha256};

mod destination;
pub(crate) use destination::{CheckedRules, Destinations};

use super::{
    AliasBudget, CHUNK, Capture, CaptureError, DataRef, DirectoryRules, FileLine, Hasher, Ignore,
    MAX_DEPTH, MODE_EXEC, MODE_FILE, SecretScan, Stream, add_rules, check_capture_ref,
    fast_import_error, quoted_len, read_whole, rules_cap,
};
use crate::fusorignore::{self, SessionIgnore, Sources};
use crate::gitname::{self, GitName};
use crate::secret::{SECRET_DIRS, is_secret_name};
use crate::snapshot::{Omission, Progress};
use crate::user_repo::{CONVERSION_ATTRS, ConversionChecker};
use crate::walk::{self, Dir, Kind, Stat};
use crate::{Caps, GitError, HarnessRepo, IgnoreSources, LINE_OVERHEAD, fold};

/// Keep each set of Git ignores together, so a negation only applies to
/// patterns from the same walk.
struct Generation {
    sources: IgnoreSources,
    digests: BTreeMap<PathBuf, [u8; 32]>,
    ignore: Ignore,
    local: BTreeMap<PathBuf, Vec<Gitignore>>,
    saved: SavedRules,
}

/// Private walks have no extra rules. Keep global excludes, info/exclude
/// and directory patterns in ascending priority, just like local matchers.
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct SavedRules {
    ignorecase: bool,
    patterns: Vec<(PathBuf, String)>,
}

impl SavedRules {
    fn add(&mut self, dir: &Path, data: &[u8], negations: bool) {
        let text = super::saved_patterns(data, negations);
        if !text.is_empty() {
            self.patterns.push((dir.to_owned(), text));
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Exclusions {
    generations: Vec<SavedRules>,
    converted: BTreeSet<PathBuf>,
}

impl Exclusions {
    pub(crate) fn sensitive(&self, scanner: &Scanner) -> bool {
        let sensitive_path = |p: &PathBuf| sensitive(scanner, p.as_os_str().as_bytes());
        self.converted.iter().any(sensitive_path)
            || self.generations.iter().any(|g| {
                g.patterns
                    .iter()
                    .any(|(dir, rules)| sensitive_path(dir) || sensitive(scanner, rules.as_bytes()))
            })
    }
}

impl Generation {
    // A generation can contain one digest per directory. Keep comparisons
    // interruptible even when every rule is unchanged.
    fn already_seen(
        &self,
        earlier: &[Self],
        poll: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<bool> {
        'generations: for g in earlier {
            if self.sources != g.sources || self.digests.len() != g.digests.len() {
                continue;
            }
            for (i, (a, b)) in self.digests.iter().zip(&g.digests).enumerate() {
                if i % 256 == 255 {
                    poll()?;
                }
                if a != b {
                    continue 'generations;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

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
    cache_repo: Option<(u64, u64)>,
    cache_before: i64,
    cache: HashMap<PathBuf, CachedFile>,
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) test_clock: Option<TestClock>,
}

#[cfg(any(test, feature = "test-util"))]
#[derive(Clone, Copy)]
pub(crate) struct TestClock {
    pub start: i64,
    pub coarse: bool,
    pub file_times: Option<(i64, i64)>,
}

/// A one-second window covers local filesystems with second or finer
/// timestamps. Allow two seconds for FAT, network mounts and unknown formats.
fn one_second_ticks(root: &Dir) -> bool {
    let Ok(fs) = rustix::fs::fstatfs(root.fd()) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        let name = fs.f_fstypename.map(|c| c as u8);
        name.starts_with(b"apfs\0") || name.starts_with(b"hfs\0")
    }
    #[cfg(target_os = "linux")]
    {
        [
            libc::EXT4_SUPER_MAGIC,
            libc::BTRFS_SUPER_MAGIC,
            libc::XFS_SUPER_MAGIC,
            libc::TMPFS_MAGIC,
        ]
        .contains(&(fs.f_type as _))
    }
}

/// Only a successful import installs a new cache. None records a withheld
/// secret, whose bytes and object ID we never keep.
struct CachedFile {
    stat: Stat,
    generation: [u8; 32],
    blob: Option<GitSha>,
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
    pub(crate) fn exclusions(&self) -> Exclusions {
        let mut generations = vec![];
        for g in &self.generations {
            if !g.saved.patterns.is_empty() && !generations.contains(&g.saved) {
                generations.push(g.saved.clone());
            }
        }
        Exclusions {
            generations,
            converted: self.converted.clone(),
        }
    }

    pub(crate) fn restore(root: &Path, exclusions: Exclusions) -> Result<Self, CaptureError> {
        let mut history = History {
            converted: exclusions.converted,
            ..History::default()
        };
        for saved in exclusions.generations {
            let sources = IgnoreSources {
                ignorecase: saved.ignorecase,
                ..IgnoreSources::default()
            };
            let ignore = Ignore::with_reader(root, &sources, |_| Ok(None))?;
            let mut local = BTreeMap::<_, Vec<_>>::new();
            for (dir, rules) in &saved.patterns {
                let mut builder = ignore.builder(&root.join(dir));
                add_rules(&mut builder, rules.as_bytes(), true);
                local
                    .entry(dir.clone())
                    .or_default()
                    .push(builder.build().map_err(io::Error::other)?);
            }
            history.generations.push(Generation {
                sources,
                digests: BTreeMap::new(),
                ignore,
                local,
                saved,
            });
        }
        Ok(history)
    }

    fn cutoff(&self, root: &Dir) -> i64 {
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(i64::MIN);
        let coarse = !one_second_ticks(root);
        #[cfg(any(test, feature = "test-util"))]
        let (start, coarse) = self
            .test_clock
            .map_or((start, coarse), |c| (c.start, c.coarse));
        if coarse {
            start - start.rem_euclid(2)
        } else {
            start
        }
    }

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
        let cutoff = self.cutoff(root);
        let h = request.repo;
        check_capture_ref(request.reference)?;
        // The same session path can now name a fresh, empty repository.
        // Invalidate both stat hits and the set of previously stored blobs,
        // while keeping the session's exclusions.
        let repo_id = h.private_identity()?;
        if self.cache_repo != Some(repo_id) {
            self.cache.clear();
        }
        let cap = rules_cap(request.caps);
        let mut external_rules = BTreeMap::new();
        let scanner = request.scanner;
        let git_rules = |path: &Path| {
            // Both info/exclude and info/attributes live in the common Git
            // directory. Keep the no-link rule there, even in linked worktrees.
            let source = if rules
                .info_exclude
                .iter()
                .any(|p| p.parent() == path.parent())
            {
                RuleSource::GitInfo
            } else {
                RuleSource::PersonalGit
            };
            external(path, cap, scanner, source)
        };
        let mut read = |path: &Path| {
            let data = git_rules(path)?;
            external_rules.insert(path.to_owned(), data.clone());
            Ok(data)
        };
        let ignore = Ignore::with_reader(request.root, rules, &mut read)?;
        let mut attributes = None;
        for (i, path) in attrs.iter().enumerate() {
            if let Some(data) = read(path)? {
                let info = i == 0 && !rules.info_exclude.is_empty();
                Attributes::get(
                    &mut attributes,
                    request.repo,
                    request.scanner,
                    rules.ignorecase,
                    &data,
                )?
                .external(info, &data)?;
            }
        }
        let mut saved = SavedRules {
            ignorecase: rules.ignorecase,
            patterns: Vec::new(),
        };
        for path in rules.excludes_file.iter().chain(&rules.info_exclude) {
            if let Some(Some(data)) = external_rules.get(path) {
                saved.add(Path::new(""), data, true);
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
            saved,
        };
        let previous = self
            .cache
            .values()
            .filter_map(|c| c.blob.as_ref())
            .collect();
        let scan_revision = scanner.revision();
        let mut key = Sha256::new();
        key.update(scan_revision.to_le_bytes());
        key.update(request.ignore.generation_count().to_le_bytes());
        key.update([rules.ignorecase as u8]);
        for (path, digest) in &generation.digests {
            key.update(path.as_os_str().as_bytes());
            key.update([0]);
            key.update(digest);
        }
        let mut cache = HashMap::with_capacity(self.cache.len());
        // An unlinked file is the transaction boundary. No Git writer or partial
        // pack survives a failed walk. Only already scanned bytes reach the file.
        let mut spool = h.spool().map_err(|e| {
            io::Error::new(
                e.kind(),
                scanner
                    .redact(&format!(
                        "cannot create snapshot spool in storage {}: {e}",
                        h.path().display()
                    ))
                    .text,
            )
        })?;
        let mut rule_checks = Vec::new();
        let mut w = Walk {
            rule_checks: &mut rule_checks,
            dev: root.stat()?.dev,
            rules: &mut generation,
            earlier: &self.generations,
            attributes,
            previous,
            cached: &self.cache,
            // A rewrite in the tick of the last walk is indistinguishable
            // from its cached stat even if this walk starts much later. Use
            // the earlier boundary in case the clock moved backwards.
            reuse_before: self.cache_before.min(cutoff),
            #[cfg(any(test, feature = "test-util"))]
            test_times: self.test_clock.and_then(|c| c.file_times),
            cache: &mut cache,
            generation: key.finalize().into(),
            marks: HashMap::new(),
            converted: &mut self.converted,
            counts: Progress::default(),
            charged: 0,
            files: Vec::new(),
            stream: Stream::new(BufWriter::new(&mut spool)),
            request,
        };
        w.directory(root, Path::new(""), 0)?;
        let counts = w.counts;
        w.stream.private_commit(
            crate::snapshot::FOLDER_MESSAGE,
            w.request.base,
            &w.files,
            || counts.report(w.request.progress),
        )?;
        w.stream.out.flush()?;
        drop(w);
        spool.rewind()?;
        let mut poll = || {
            counts.report(request.progress)?;
            if scanner.revision() != scan_revision {
                return Err(io::Error::other(
                    "secret scan rules changed during snapshot",
                ));
            }
            Ok(())
        };
        // Comparing generations can itself be cancelled. Do it before the
        // recheck so nothing can interrupt saving a newly validated rule set.
        let remember = !generation.already_seen(&self.generations, &mut poll)?;
        validate()?;
        for (path, data) in external_rules {
            if git_rules(&path)? != data {
                return Err(io::Error::other(format!(
                    "Git rules file {} changed during snapshot",
                    path.display()
                ))
                .into());
            }
        }
        super::rules::validate(root, &rule_checks, request.caps, &mut poll)?;
        // Exclusions last for the session even if import or publication fails.
        if remember {
            self.generations.push(generation);
        }
        poll()?;
        let mut git = h.private_import()?;
        // The spool can be as large as the entire snapshot. Dropping the
        // unfinished importer on cancellation kills it and reaps the child.
        while io::copy(&mut (&mut spool).take(CHUNK as u64), git.input())? == CHUNK as u64 {
            poll()?;
        }
        let commit = git.finish_mark().map_err(fast_import_error)?;
        let tree = h
            .resolve(&format!("{commit}^{{tree}}"))?
            .ok_or_else(|| GitError::Refused("missing snapshot tree".into()))?;
        poll()?;
        h.pin(request.reference, &commit)?;
        self.cache_repo = Some(repo_id);
        self.cache_before = cutoff;
        self.cache = cache;
        Ok(Capture {
            commit,
            tree,
            flags: Vec::new(),
            bytes_streamed: counts.bytes_streamed,
        })
    }
}

struct Walk<'a, 'b> {
    request: &'a mut Request<'b>,
    dev: u64,
    rules: &'a mut Generation,
    rule_checks: &'a mut Vec<DirectoryRules>,
    earlier: &'a [Generation],
    attributes: Option<Attributes>,
    previous: BTreeSet<&'a GitSha>,
    cached: &'a HashMap<PathBuf, CachedFile>,
    reuse_before: i64,
    #[cfg(any(test, feature = "test-util"))]
    test_times: Option<(i64, i64)>,
    cache: &'a mut HashMap<PathBuf, CachedFile>,
    generation: [u8; 32],
    marks: HashMap<GitSha, u64>,
    converted: &'a mut BTreeSet<PathBuf>,
    counts: Progress,
    charged: u64,
    files: Vec<FileLine>,
    stream: Stream<BufWriter<&'a mut File>>,
}

/// State to discard if the final check of a directory withholds its subtree.
/// Entries and bytes read still count toward the work done by the walk.
struct Checkpoint {
    files: usize,
    checks: usize,
    cache: usize,
    next_mark: u64,
    offset: u64,
    streamed: u64,
    charged: u64,
}

impl Walk<'_, '_> {
    fn checkpoint(&mut self) -> io::Result<Checkpoint> {
        // Include buffered bytes without flushing at every directory.
        let out = &mut self.stream.out;
        Ok(Checkpoint {
            files: self.files.len(),
            checks: self.rule_checks.len(),
            cache: self.cache.len(),
            next_mark: self.stream.next_mark,
            offset: out.get_mut().stream_position()? + out.buffer().len() as u64,
            streamed: self.counts.bytes_streamed,
            charged: self.charged,
        })
    }

    fn rollback(&mut self, path: &Path, start: Checkpoint) -> io::Result<()> {
        self.rule_checks.truncate(start.checks);
        self.files.truncate(start.files);
        if self.cache.len() > start.cache {
            self.cache.retain(|p, _| !p.starts_with(path));
        }
        if self.stream.next_mark != start.next_mark {
            // Seek flushes the buffer. Truncate too, so Git never sees even
            // unreachable blobs and a sibling can safely reuse these marks.
            self.stream.out.seek(SeekFrom::Start(start.offset))?;
            self.stream.out.get_ref().set_len(start.offset)?;
            self.stream.next_mark = start.next_mark;
            self.marks.retain(|_, mark| *mark < start.next_mark);
        }
        self.counts.bytes_streamed = start.streamed;
        self.charged = start.charged;
        Ok(())
    }

    fn report(&mut self) -> io::Result<()> {
        self.counts.report(self.request.progress)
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
        let parent_generation = self.generation;
        let cap = self.request.caps.entries;
        let left = cap.saturating_sub(self.counts.entries);
        let names = dir.names_while(usize::try_from(left).unwrap_or(usize::MAX), || {
            self.counts.entries += 1;
            if self.counts.entries % 256 == 1 {
                self.report()?;
            }
            Ok(())
        });
        let names = match names {
            Err(e) if depth != 0 && e.kind() == io::ErrorKind::PermissionDenied => {
                self.request
                    .omissions
                    .insert(path.to_owned(), Omission::CaptureRefused);
                return Ok(());
            }
            result => result?,
        };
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
        let mut checks = DirectoryRules::new(dir, path, depth, &names)?;
        let mut has_attrs = false;
        for name in &names {
            let attr = match fold::rules_fold_bytes(name).as_str() {
                ".gitignore" => false,
                ".gitattributes" => true,
                _ => continue,
            };
            let rule_path = path.join(OsStr::from_bytes(name));
            if sensitive(self.request.scanner, rule_path.as_os_str().as_bytes()) {
                return Err(io::Error::other("a rules path is sensitive").into());
            }
            let context = |e: io::Error| {
                io::Error::new(
                    e.kind(),
                    format!("Git rules file {}: {e}", rule_path.display()),
                )
            };
            let st = dir.lstat(name).map_err(context)?;
            if dir.crosses_mount(name, self.dev, &st)? || st.kind != Kind::File || st.size > cap {
                return Err(context(io::Error::other("unsafe or oversized file")).into());
            }
            if !attr && name != b".gitignore" {
                aliases.charge(st.size).map_err(io::Error::other)?;
            }
            let data = read_rule(dir, name, &st).map_err(|e| context(io::Error::other(e)))?;
            // Scopes nest. A rule change in one directory invalidates that
            // subtree without evicting unrelated siblings.
            self.generation = Sha256::new()
                .chain_update(self.generation)
                .chain_update(name)
                .chain_update([0])
                .chain_update(&data)
                .finalize()
                .into();
            checks.record(name, st, Some(&data));
            if attr {
                if has_attrs {
                    return Err(io::Error::other("ambiguous .gitattributes files").into());
                }
                has_attrs = true;
                let attrs = Attributes::get(
                    &mut self.attributes,
                    self.request.repo,
                    self.request.scanner,
                    self.rules.sources.ignorecase,
                    &data,
                )?;
                attrs.add(&path.join(".gitattributes"), &data)?;
            } else {
                let mut builder = self.rules.ignore.builder(&self.request.root.join(path));
                add_rules(&mut builder, &data, name == b".gitignore");
                self.rules.saved.add(path, &data, name == b".gitignore");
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
        self.rule_checks.push(checks);
        for (i, name) in names.iter().enumerate() {
            if i % 256 == 255 {
                self.report()?;
            }
            let child = path.join(OsStr::from_bytes(name));
            self.charge(
                &child,
                quoted_len(child.as_os_str().as_bytes()) + LINE_OVERHEAD,
            )?;
            let why = match self.entry(dir, name, &child, depth) {
                Ok(None) => continue,
                Ok(Some(why)) | Err(EntryError::Omit(why)) => why,
                Err(EntryError::Fatal(e)) => return Err(e),
            };
            if why == Omission::Converted {
                self.converted.insert(child.clone());
            }
            self.request.omissions.insert(child, why);
        }
        if depth == 0 {
            self.report()?;
        }
        self.generation = parent_generation;
        Ok(())
    }

    fn entry(
        &mut self,
        dir: &Dir,
        name: &[u8],
        path: &Path,
        depth: usize,
    ) -> Result<Option<Omission>, EntryError> {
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
        let st = entry_io(dir.lstat(name), path)?;
        let is_dir = st.kind == Kind::Dir;
        if depth == 0 && is_dir && name.starts_with(b".fusor-") && name.ends_with(b".stage") {
            return Ok(Some(Omission::LandingStage));
        }
        if self.request.repo.omitted(path, is_dir)?
            || self.converted.contains(path)
            || self.request.ignore.matches_as_written(path, is_dir)
            || self.rules.ignored(path, is_dir)
            || self.earlier.iter().any(|g| g.ignored(path, is_dir))
        {
            return Ok(Some(Omission::Ignored));
        }
        if entry_io(dir.crosses_mount(name, self.dev, &st), path)? {
            return Ok(Some(Omission::Mount));
        }
        match st.kind {
            Kind::Symlink => Ok(Some(Omission::Link)),
            Kind::Other => Ok(Some(Omission::SpecialFile)),
            Kind::Dir => {
                let sub = entry_io(dir.open_dir(name), path)?;
                if !st.same_file(&entry_io(sub.stat(), path)?) {
                    return Ok(Some(Omission::Changed));
                }
                if entry_io(nested(&sub), path)? {
                    return Ok(Some(Omission::NestedRepository));
                }
                let start = self.checkpoint()?;
                self.directory(&sub, path, depth + 1)?;
                let unchanged = || -> io::Result<bool> {
                    Ok(st.same_file(&dir.lstat(name)?) && !nested(&sub)?)
                };
                match entry_io(unchanged(), path) {
                    Ok(true) => Ok(None),
                    result => {
                        self.rollback(path, start)?;
                        result.map(|_| Some(Omission::Changed))
                    }
                }
            }
            Kind::File if st.size > self.request.caps.per_file => Ok(Some(Omission::Oversize)),
            Kind::File => {
                if let Some(attrs) = &mut self.attributes
                    && attrs.converts(path).map_err(CaptureError::from)?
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
    ) -> Result<Option<Omission>, EntryError> {
        // Fake only the cache's timestamps. Keep the actual descriptor and
        // live entry checks in force while reading the file.
        let stamp = *st;
        #[cfg(any(test, feature = "test-util"))]
        let stamp = self.test_times.map_or(stamp, |(mtime, ctime)| Stat {
            mtime: (mtime, 0),
            ctime: (ctime, 0),
            ..stamp
        });
        if stamp.mtime.0 < self.reuse_before
            && stamp.ctime.0 < self.reuse_before
            && let Some(old) = self.cached.get(path)
            && old.generation == self.generation
            && stamp.unchanged(&old.stat)
        {
            self.cache.insert(
                path.to_owned(),
                CachedFile {
                    stat: stamp,
                    generation: self.generation,
                    blob: old.blob.clone(),
                },
            );
            let Some(blob) = &old.blob else {
                return Ok(Some(Omission::SecretContent));
            };
            self.add_file(path, st, DataRef::Object(blob.clone()));
            return Ok(None);
        }
        let mut f = entry_io(dir.open_file(name), path)?;
        if !st.unchanged(&entry_io(walk::fstat(&f), path)?) {
            return Ok(Some(Omission::Changed));
        }
        // One bounded buffer, scanned and hashed as it fills. A second read
        // could send Git different bytes from the ones the scanner approved.
        let mut bytes = vec![0; usize::try_from(st.size).map_err(io::Error::other)?];
        let mut scan = SecretScan::new(Some(self.request.scanner));
        let mut hasher = Hasher::blob(self.request.repo.hash_object_format(), st.size);
        for chunk in bytes.chunks_mut(CHUNK) {
            entry_io(f.read_exact(chunk), path)?;
            scan.push(chunk);
            hasher.update(chunk);
            self.counts.bytes_read += chunk.len() as u64;
            if chunk.len() == CHUNK {
                self.report()?;
            }
        }
        if entry_io(f.read(&mut [0]), path)? != 0
            || !st.unchanged(&entry_io(walk::fstat(&f), path)?)
            || !st.unchanged(&entry_io(dir.lstat(name), path)?)
        {
            return Ok(Some(Omission::Changed));
        }
        let blob = if scan.finish().is_some() {
            None
        } else {
            Some(GitSha::parse(&hasher.finish()).map_err(io::Error::other)?)
        };
        self.cache.insert(
            path.to_owned(),
            CachedFile {
                stat: stamp,
                generation: self.generation,
                blob: blob.clone(),
            },
        );
        let Some(sha) = blob else {
            return Ok(Some(Omission::SecretContent));
        };
        let data = if self.previous.contains(&sha) {
            DataRef::Object(sha)
        } else if let Some(mark) = self.marks.get(&sha) {
            DataRef::Mark(*mark)
        } else {
            self.charge(path, st.size + LINE_OVERHEAD)?;
            let mark = self.stream.begin_blob(st.size)?;
            self.stream.payload(&bytes)?;
            self.stream.end_blob()?;
            self.counts.bytes_streamed += st.size;
            self.marks.insert(sha, mark);
            DataRef::Mark(mark)
        };
        self.add_file(path, st, data);
        Ok(None)
    }

    fn add_file(&mut self, path: &Path, st: &Stat, data: DataRef) {
        self.files.push(FileLine {
            mode: if st.owner_exec { MODE_EXEC } else { MODE_FILE },
            data,
            path: path.as_os_str().as_bytes().to_owned(),
        });
    }
}

// Only explicitly marked reads of ordinary live entries can become
// omissions. In particular an identical OS error from the spool, a rule
// file, or the attribute checker must still abort the capture.
enum EntryError {
    Omit(Omission),
    Fatal(CaptureError),
}

impl From<CaptureError> for EntryError {
    fn from(e: CaptureError) -> Self {
        Self::Fatal(e)
    }
}

impl From<io::Error> for EntryError {
    fn from(e: io::Error) -> Self {
        Self::Fatal(e.into())
    }
}

fn entry_io<T>(result: io::Result<T>, path: &Path) -> Result<T, EntryError> {
    result.map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => EntryError::Omit(Omission::CaptureRefused),
        io::ErrorKind::NotFound
        | io::ErrorKind::UnexpectedEof
        | io::ErrorKind::NotADirectory
        | io::ErrorKind::IsADirectory => EntryError::Omit(Omission::Changed),
        _ if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ESTALE)) => {
            EntryError::Omit(Omission::Changed)
        }
        _ => io::Error::new(e.kind(), format!("cannot capture {}: {e}", path.display())).into(),
    })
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
pub(crate) fn exclusions(
    root: &Dir,
    storage: &Path,
    scanner: &Scanner,
) -> Result<Sources, CaptureError> {
    let cap = fusorignore::MAX_FILE_BYTES;
    let name = fusorignore::REPO_FILE.as_bytes();
    let repo = rules_file(
        Path::new(fusorignore::REPO_FILE),
        scanner,
        "Fusor ignore file",
        || {
            let st = root.lstat(name)?;
            if st.kind != Kind::File
                || st.size > cap
                || root.crosses_mount(name, root.stat()?.dev, &st)?
            {
                return Err(io::Error::other("unsafe or oversized file").into());
            }
            read_rule(root, name, &st)
        },
    )?;
    let user = external(
        &storage.join(fusorignore::USER_FILE),
        cap,
        scanner,
        RuleSource::PersonalFusor,
    )?;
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

/// Report the configured name, never the target of a personal link.
fn rules_file(
    path: &Path,
    scanner: &Scanner,
    label: &str,
    read: impl FnOnce() -> Result<Vec<u8>, CaptureError>,
) -> Result<Option<Vec<u8>>, CaptureError> {
    if is_secret_name(path) || sensitive(scanner, path.as_os_str().as_bytes()) {
        return Err(io::Error::other(format!("the {label} path is sensitive")).into());
    }
    match read() {
        Ok(bytes) => Ok(Some(bytes)),
        Err(CaptureError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(CaptureError::Io(e)) => Err(io::Error::new(
            e.kind(),
            format!("cannot read {label} {}: {e}", path.display()),
        )
        .into()),
        Err(e) => Err(e),
    }
}

enum RuleSource {
    GitInfo,
    PersonalGit,
    PersonalFusor,
}

/// Personal dotfiles may be links. Resolve them once, then open each
/// component without following links so a later swap cannot redirect a read.
fn external(
    path: &Path,
    cap: u64,
    scanner: &Scanner,
    source: RuleSource,
) -> Result<Option<Vec<u8>>, CaptureError> {
    let label = match source {
        RuleSource::PersonalFusor => "Fusor ignore file",
        RuleSource::PersonalGit | RuleSource::GitInfo => "Git rules file",
    };
    rules_file(path, scanner, label, || {
        let resolved;
        let path = if matches!(source, RuleSource::GitInfo) {
            path
        } else {
            resolved = match path.canonicalize() {
                Err(missing) if missing.kind() == io::ErrorKind::NotFound => {
                    // The file may be absent under a valid link (e.g. ~/.config).
                    // A dangling link at the file or a parent is a broken source.
                    for prefix in path.ancestors() {
                        match prefix.symlink_metadata() {
                            Ok(st)
                                if st.is_symlink()
                                    && (prefix == path || !prefix.try_exists()?) =>
                            {
                                return Err(io::Error::other("dangling symbolic link").into());
                            }
                            Ok(_) => break,
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    return Err(missing.into());
                }
                result => result?,
            };
            if is_secret_name(&resolved) || sensitive(scanner, resolved.as_os_str().as_bytes()) {
                return Err(io::Error::other("the target path is sensitive").into());
            }
            &resolved
        };
        let file = path
            .file_name()
            .ok_or_else(|| io::Error::other("invalid path"))?;
        let parent = path
            .parent()
            .and_then(|p| p.strip_prefix("/").ok())
            .ok_or_else(|| io::Error::other("relative path"))?;
        let mut dir = Dir::open_root(Path::new("/"))?;
        for name in parent.components() {
            dir = dir.open_dir(name.as_os_str().as_bytes())?;
        }
        let st = dir.lstat(file.as_bytes())?;
        if st.kind != Kind::File || st.size > cap {
            return Err(io::Error::other("unsafe or oversized file").into());
        }
        read_rule(&dir, file.as_bytes(), &st)
    })
}

/// Evaluate attributes as data with Git's own matcher, including macros,
/// quoted patterns and normal precedence. Give it only a disposable bare repo
/// containing scanned rules. No work tree, user index, hooks or filters.
struct Attributes {
    checker: Option<ConversionChecker>,
    repo: HarnessRepo,
    tip: GitSha,
    _temp: crate::harness::Scratch,
}

impl Attributes {
    fn get<'a>(
        slot: &'a mut Option<Self>,
        repo: &HarnessRepo,
        scanner: &Scanner,
        ignorecase: bool,
        data: &[u8],
    ) -> Result<&'a mut Self, CaptureError> {
        if sensitive(scanner, data) {
            return Err(io::Error::other("cannot safely store sensitive attribute rules").into());
        }
        if let Some(attrs) = slot {
            return Ok(attrs);
        }
        let (temp, repo, tip) = repo.rules_scratch(ignorecase)?;
        Ok(slot.insert(Self {
            checker: None,
            repo,
            tip,
            _temp: temp,
        }))
    }

    fn external(&self, info: bool, data: &[u8]) -> io::Result<()> {
        self.repo.write_attributes(info, data)
    }

    fn add(&mut self, path: &Path, bytes: &[u8]) -> Result<(), GitError> {
        self.checker = None;
        let mut proc = self.repo.private_import()?;
        let mut stream = Stream::new(proc.input());
        let mark = stream.begin_blob(bytes.len() as u64)?;
        stream.payload(bytes)?;
        stream.end_blob()?;
        let file = FileLine {
            mode: MODE_FILE,
            data: DataRef::Mark(mark),
            path: path.as_os_str().as_bytes().to_vec(),
        };
        stream.private_commit("attributes\n", &self.tip, &[file], || Ok(()))?;
        self.tip = proc.finish_mark()?;
        Ok(())
    }

    fn converts(&mut self, path: &Path) -> Result<bool, GitError> {
        let checker = match &mut self.checker {
            Some(c) => c,
            slot => slot.insert(ConversionChecker {
                attrs: self.repo.git().attr_checker(
                    &CONVERSION_ATTRS,
                    &self.tip,
                    Path::new("attributes"),
                )?,
            }),
        };
        Ok(checker.check(path)?.is_some())
    }
}
