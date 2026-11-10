//! The trust store: which directories the user has trusted, and which content hashes.
//!
//! Persisted at `trust.json` in the Fusor home (`~/.fusor`, or `FUSOR_HOME`) as
//!
//! ```text
//! { "dirs": ["<canonical path>", ...], "content": { "<kind>": ["<sha256>", ...] } }
//! ```
//!
//! Trusting a directory trusts everything under it, never anything above it. Paths are
//! compared after canonicalization, component by component and byte for byte: a queried
//! path is resolved (symlinks and `..`) before lookup, and stored entries are matched as
//! written, never re-resolved, so a symlink swapped in later cannot carry trust to another
//! directory. On a case-insensitive volume (the macOS default) canonicalizing returns the
//! on-disk case, so a differently-cased spelling of a trusted directory is trusted; on a
//! case-sensitive volume it names a different directory and is not.
//!
//! The file is written atomically with mode 0600, under a directory created with mode
//! 0700. A file that cannot be read or does not parse, that lists `/`, the home directory
//! or an ancestor of it, that others can write or that sits in a directory others can
//! write, or that the current user does not own along with its directory, is an error
//! from `load`, never an empty or partial store, so it cannot fail open.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

use crate::settings::TrustState;

const TRUST_FILE: &str = "trust.json";

/// Errors from the trust store.
#[derive(Debug)]
pub enum TrustError {
    /// `path` could not be read, resolved or written.
    Io { path: PathBuf, source: io::Error },
    /// `trust.json` does not parse or holds an invalid entry. It is left as it is.
    Corrupt { path: PathBuf, reason: String },
    /// `trust.json` or its directory (`path`) is writable by group or others, or is not
    /// owned by the current user, so someone else could have added trust.
    Insecure { path: PathBuf, reason: String },
    /// A content hash that is not 64 lowercase hex digits.
    InvalidHash(String),
    /// `dir` is `/`, the home directory or an ancestor of it. Trusting it would trust
    /// every repo cloned below, including through a stray `~/.git`.
    TooBroad { dir: PathBuf },
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Corrupt { path, reason } => write!(
                f,
                "{} is corrupt, so nothing is trusted: {reason}",
                path.display()
            ),
            Self::Insecure { path, reason } => {
                write!(f, "{} {reason}, so nothing is trusted", path.display())
            }
            Self::InvalidHash(h) => write!(f, "{h:?} is not a lowercase hex SHA-256"),
            Self::TooBroad { dir } => write!(
                f,
                "refusing to trust {}: it is the root, the home directory or above it, \
                 which would trust every repo below",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for TrustError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> TrustError + '_ {
    move |source| TrustError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Kinds of repo-supplied content trusted by hash rather than by directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Hook,
    McpServer,
    Gate,
    SetupCommand,
    Profile,
    SkillCommand,
}

impl ContentKind {
    /// The key under `content` in `trust.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::McpServer => "mcp_server",
            Self::Gate => "gate",
            Self::SetupCommand => "setup_command",
            Self::Profile => "profile",
            Self::SkillCommand => "skill_command",
        }
    }
}

/// The persisted trust, loaded from and written back to `trust.json`.
#[derive(Debug, Clone)]
pub struct TrustStore {
    file: PathBuf,
    /// `ConfigPaths::home`, canonicalized when it resolves.
    home: PathBuf,
    dirs: Vec<PathBuf>,
    /// Keyed by kind name, so kinds a newer Fusor wrote survive a rewrite.
    content: BTreeMap<String, BTreeSet<String>>,
}

impl TrustStore {
    /// Loads `trust.json` from `fusor_dir`. `home` is `ConfigPaths::home`: a stored entry
    /// that is `/`, `home` or an ancestor of it makes the file invalid. A missing file
    /// trusts nothing. On any error the caller must treat every directory as untrusted
    /// (`TrustView::run_grant_only` still serves `--trust`); the file is left untouched.
    pub fn load(fusor_dir: &Path, home: &Path) -> Result<Self, TrustError> {
        let file = fusor_dir.join(TRUST_FILE);
        let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        let (dirs, content) = read_file(&file, &home)?.unwrap_or_default();
        Ok(Self {
            file,
            home,
            dirs,
            content,
        })
    }

    /// Whether `dir` is trusted: its canonical path is a listed directory or lies under
    /// one. Callers must pass `ConfigPaths::project_root`, not the working directory,
    /// because settings and instructions are read from the project root, which can be an
    /// ancestor of the working directory. A path that cannot be resolved is untrusted.
    pub fn state_for(&self, dir: &Path) -> TrustState {
        state_for(self.dirs.iter().map(PathBuf::as_path), dir)
    }

    /// Trusts `dir` and its descendants, and writes `trust.json` before returning. Entries
    /// another process added since `load` are kept. On error nothing changes.
    ///
    /// Refuses (`TooBroad`) `/`, the home directory given to `load` and every ancestor of
    /// it.
    pub fn trust_dir(&mut self, dir: &Path) -> Result<(), TrustError> {
        let canonical = fs::canonicalize(dir).map_err(io_err(dir))?;
        if too_broad(&canonical, &self.home) {
            return Err(TrustError::TooBroad { dir: canonical });
        }
        if !canonical.is_dir() {
            return Err(TrustError::Io {
                path: canonical,
                source: io::Error::from(io::ErrorKind::NotADirectory),
            });
        }
        if canonical.to_str().is_none() {
            return Err(TrustError::Io {
                path: canonical,
                source: io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"),
            });
        }
        self.update(|next| {
            if !next.dirs.contains(&canonical) {
                next.dirs.push(canonical);
            }
        })
    }

    /// The persisted trust alone.
    pub fn view(&self) -> TrustView {
        TrustView {
            dirs: self.dirs.clone(),
            run_grant: None,
        }
    }

    /// The persisted trust plus `dir` and its descendants, for this run only (`--trust`).
    /// Writes nothing. If `dir` cannot be resolved, nothing is granted.
    pub fn with_run_grant(&self, dir: &Path) -> TrustView {
        TrustView {
            dirs: self.dirs.clone(),
            run_grant: fs::canonicalize(dir).ok(),
        }
    }

    /// Whether content of `kind` with this SHA-256 (lowercase hex) has been trusted.
    pub fn is_content_trusted(&self, kind: ContentKind, sha256: &str) -> bool {
        self.content
            .get(kind.as_str())
            .is_some_and(|hashes| hashes.contains(sha256))
    }

    /// Trusts content of `kind` with this SHA-256 (lowercase hex), and writes `trust.json`
    /// before returning. On error nothing changes.
    pub fn trust_content(&mut self, kind: ContentKind, sha256: &str) -> Result<(), TrustError> {
        if !is_sha256(sha256) {
            return Err(TrustError::InvalidHash(sha256.to_string()));
        }
        self.update(|next| {
            next.content
                .entry(kind.as_str().to_string())
                .or_default()
                .insert(sha256.to_string());
        })
    }

    /// Merges in what is on disk now, applies `change`, writes the result, and only then
    /// adopts it, so a failed write leaves this store as it was.
    fn update(&mut self, change: impl FnOnce(&mut Self)) -> Result<(), TrustError> {
        let mut next = self.clone();
        if let Some((dirs, content)) = read_file(&self.file, &self.home)? {
            for dir in dirs {
                if !next.dirs.contains(&dir) {
                    next.dirs.push(dir);
                }
            }
            for (kind, hashes) in content {
                next.content.entry(kind).or_default().extend(hashes);
            }
        }
        change(&mut next);
        next.save()?;
        *self = next;
        Ok(())
    }

    fn save(&self) -> Result<(), TrustError> {
        let dir = self.file.parent().expect("trust.json has a parent");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(io_err(dir))?;
        let dirs: Vec<&str> = self.dirs.iter().filter_map(|d| d.to_str()).collect();
        let doc = json!({ "dirs": dirs, "content": self.content });
        let mut bytes = serde_json::to_vec_pretty(&doc).expect("JSON values serialize");
        bytes.push(b'\n');
        write_atomic(&self.file, &bytes).map_err(io_err(&self.file))
    }
}

/// Persisted trust, optionally plus a one-run grant, as handed to the loaders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustView {
    dirs: Vec<PathBuf>,
    run_grant: Option<PathBuf>,
}

impl TrustView {
    /// Trust for `dir` and its descendants for this run only, without reading
    /// `trust.json`, so `--trust` works even when that file is broken. If `dir` cannot be
    /// resolved, nothing is granted.
    pub fn run_grant_only(dir: &Path) -> Self {
        Self {
            dirs: Vec::new(),
            run_grant: fs::canonicalize(dir).ok(),
        }
    }

    /// Whether `dir` is trusted by a persisted directory or the run grant, with the same
    /// rule and the same requirement as `TrustStore::state_for`: pass the project root.
    pub fn state_for(&self, dir: &Path) -> TrustState {
        state_for(
            self.dirs
                .iter()
                .chain(&self.run_grant)
                .map(PathBuf::as_path),
            dir,
        )
    }

    /// `state_for` as a function, for `load_launch_instructions`.
    pub fn as_fn(&self) -> impl Fn(&Path) -> TrustState + '_ {
        move |dir| self.state_for(dir)
    }
}

fn state_for<'a>(mut trusted: impl Iterator<Item = &'a Path>, dir: &Path) -> TrustState {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return TrustState::Untrusted;
    };
    if trusted.any(|t| canonical.starts_with(t)) {
        TrustState::Trusted
    } else {
        TrustState::Untrusted
    }
}

type Contents = (Vec<PathBuf>, BTreeMap<String, BTreeSet<String>>);

/// Whether trusting `dir` would trust `/`, `home` or an ancestor of `home`: the rule
/// [`TrustStore::trust_dir`] applies. Pass both canonical, as `trust_dir` does; the
/// comparison is by component and does not resolve anything.
pub fn too_broad(dir: &Path, home: &Path) -> bool {
    dir.parent().is_none() || home.starts_with(dir)
}

/// Reads and validates `trust.json`. `Ok(None)` when it does not exist.
fn read_file(path: &Path, home: &Path) -> Result<Option<Contents>, TrustError> {
    let dir = path.parent().expect("trust.json has a parent");
    let dir_meta = match fs::metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(dir)(e)),
    };
    let insecure = |path: &Path, reason: String| TrustError::Insecure {
        path: path.to_path_buf(),
        reason,
    };
    if dir_meta.mode() & 0o022 != 0 {
        let reason = format!(
            "has mode {:o}, which others can write",
            dir_meta.mode() & 0o777
        );
        return Err(insecure(dir, reason));
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err(path)(e)),
    };
    let meta = file.metadata().map_err(io_err(path))?;
    if meta.mode() & 0o022 != 0 {
        let reason = format!("has mode {:o}, which others can write", meta.mode() & 0o777);
        return Err(insecure(path, reason));
    }
    let euid = rustix::process::geteuid().as_raw();
    if let Some(reason) = owner_problem(dir_meta.uid(), meta.uid(), euid) {
        return Err(insecure(path, reason));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io_err(path))?;
    parse(&bytes, home)
        .map(Some)
        .map_err(|reason| TrustError::Corrupt {
            path: path.to_path_buf(),
            reason,
        })
}

fn parse(bytes: &[u8], home: &Path) -> Result<Contents, String> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let doc = doc.as_object().ok_or("the top level is not an object")?;

    let mut dirs = Vec::new();
    for entry in array(doc, "dirs")? {
        let dir = entry
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| format!("dirs entry {entry} is not a string"))?;
        let plain = dir
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        if !dir.is_absolute() || !plain {
            return Err(format!(
                "dirs entry {entry} is not an absolute, resolved path"
            ));
        }
        if too_broad(&dir, home) {
            return Err(format!(
                "dirs entry {entry} is the root, the home directory or above it"
            ));
        }
        dirs.push(dir);
    }

    let mut content = BTreeMap::new();
    let empty = Map::new();
    let kinds = match doc.get("content") {
        None => &empty,
        Some(v) => v.as_object().ok_or("content is not an object")?,
    };
    for kind in kinds.keys() {
        let mut hashes = BTreeSet::new();
        for hash in array(kinds, kind)? {
            match hash.as_str() {
                Some(h) if is_sha256(h) => hashes.insert(h.to_string()),
                _ => return Err(format!("content.{kind} entry {hash} is not a SHA-256")),
            };
        }
        content.insert(kind.clone(), hashes);
    }
    Ok((dirs, content))
}

/// The array at `key`, or an empty one when it is absent.
fn array<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    match obj.get(key) {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| format!("{key} is not an array")),
    }
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Writes `bytes` to `path` through a synced mode 0600 temporary file and a rename, so
/// readers see either the old file or the whole new one. Once the rename has succeeded
/// the write stands: a failure to sync the directory afterwards is logged, not returned.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().expect("trust.json has a parent");
    let (mut file, tmp) = loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{TRUST_FILE}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => break (file, tmp),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if let Err(e) = File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!(dir = %dir.display(), error = %e, "trust.json written, but syncing its directory failed");
    }
    Ok(())
}

/// Why `trust.json` (owned by `file_uid`) in a directory owned by `dir_uid` cannot be
/// trusted by a process running as `euid`, if it cannot. Both must be the process's own:
/// anyone who could create the directory could otherwise plant a private-looking file.
fn owner_problem(dir_uid: u32, file_uid: u32, euid: u32) -> Option<String> {
    if dir_uid != euid {
        Some(format!(
            "is in a directory owned by uid {dir_uid}, not the current uid {euid}"
        ))
    } else if file_uid != euid {
        Some(format!(
            "is owned by uid {file_uid}, not the current uid {euid}"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::owner_problem;

    #[test]
    fn the_file_and_its_directory_must_be_owned_by_the_current_user() {
        assert_eq!(owner_problem(501, 501, 501), None);
        // Another user owns both: they could have planted the home and the file.
        assert!(owner_problem(502, 502, 501).is_some());
        assert!(owner_problem(501, 502, 501).is_some());
        assert!(owner_problem(502, 501, 501).is_some());
        // Root gets no exemption.
        assert!(owner_problem(501, 501, 0).is_some());
    }
}
