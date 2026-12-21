//! Read-only filesystem access for config loading, with the stored-credential guard.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Other tools' stored login credentials, which Fusor never reads. Each entry is a path
/// suffix matched against a path's trailing components, ignoring ASCII case so that a
/// case-insensitive filesystem cannot slip a variant past it. `.credentials.json` is
/// Claude Code's (under `~/.claude` or `$CLAUDE_CONFIG_DIR`); `.codex/auth.json` is
/// Codex's. `StdFs` also refuses `$CODEX_HOME/auth.json`.
pub const NEVER_READ: &[&str] = &[".credentials.json", ".codex/auth.json"];

/// Why a bounded read refused what it opened. It is the inner error of the `io::Error`,
/// so a caller can tell it from a file that could not be opened at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotBounded {
    NotRegular,
    /// Over this cap, in bytes.
    TooLarge(u64),
}

impl std::fmt::Display for NotBounded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const MIB: u64 = 1 << 20;
        match *self {
            Self::NotRegular => f.write_str("not a regular file"),
            Self::TooLarge(cap) if cap >= MIB && cap % MIB == 0 => {
                write!(f, "larger than {} MiB", cap / MIB)
            }
            Self::TooLarge(cap) => write!(f, "larger than {cap} bytes"),
        }
    }
}

impl std::error::Error for NotBounded {}

impl NotBounded {
    /// Whether `e` is one of these, and not an error of the open or the read.
    pub fn is(e: &io::Error) -> bool {
        e.get_ref().is_some_and(|inner| inner.is::<Self>())
    }
}

/// The filesystem operations config loading needs. Nothing here writes.
pub trait ReadFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>>;
    /// Open a bounded regular file for a prefix read. The real filesystem can stop
    /// after a header. In-memory trees can fall back to their bounded bytes.
    fn open_bounded(&self, p: &Path, cap: u64) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(io::Cursor::new(self.read_bounded(p, cap)?)))
    }
    /// Reads a regular file of at most `cap` bytes, following links.
    fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
        let bytes = self.read(p)?;
        if bytes.len() as u64 > cap {
            return Err(io::Error::other(NotBounded::TooLarge(cap)));
        }
        Ok(bytes)
    }

    fn exists(&self, p: &Path) -> bool;
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>>;
    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf>;
    /// Where the link at `p` leads, as its text says, without following it; `None` when
    /// `p` is not a link. A filesystem that cannot say fails, and a caller that asks
    /// treats that as a path it may not read.
    fn read_link(&self, _p: &Path) -> io::Result<Option<PathBuf>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this filesystem cannot say where a link leads",
        ))
    }
    /// Whether `p` is a directory, following links.
    fn is_dir(&self, p: &Path) -> bool {
        self.read_dir(p).is_ok()
    }
}

/// One settings load. The first read of a path decides its bytes or error for both
/// read methods. Read the folder's files with their usual bound first.
pub struct OnceFs<'a> {
    inner: &'a dyn ReadFs,
    reads: RefCell<BTreeMap<PathBuf, io::Result<Vec<u8>>>>,
}

impl<'a> OnceFs<'a> {
    pub fn new(inner: &'a dyn ReadFs) -> Self {
        Self {
            inner,
            reads: RefCell::default(),
        }
    }

    fn capture(&self, p: &Path, read: impl FnOnce() -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
        let mut reads = self.reads.borrow_mut();
        match reads.entry(p.to_owned()).or_insert_with(read) {
            Ok(bytes) => Ok(bytes.clone()),
            Err(e) => {
                // io::Error isn't Clone. Preserve OS errors and the typed bounded-read
                // refusal as well as the kind and message used by the parser.
                if let Some(code) = e.raw_os_error() {
                    return Err(io::Error::from_raw_os_error(code));
                }
                if let Some(why) = e.get_ref().and_then(|e| e.downcast_ref::<NotBounded>()) {
                    return Err(io::Error::new(e.kind(), *why));
                }
                Err(io::Error::new(e.kind(), e.to_string()))
            }
        }
    }
}

impl ReadFs for OnceFs<'_> {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.capture(p, || self.inner.read(p))
    }

    fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
        self.capture(p, || self.inner.read_bounded(p, cap))
    }

    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.inner.read_dir(p)
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.inner.canonicalize(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
}

/// The real filesystem. `read` refuses every `NEVER_READ` path, before and after
/// resolving symlinks, so no caller can read one by mistake.
#[derive(Debug, Clone)]
pub struct StdFs {
    /// Exact refused files beyond the `NEVER_READ` suffixes: `$CODEX_HOME/auth.json`.
    refused: Vec<PathBuf>,
}

impl StdFs {
    /// `env` supplies `CODEX_HOME`, which moves Codex's `auth.json`.
    pub fn new(env: &BTreeMap<String, String>) -> Self {
        let refused = env
            .get("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(|home| Path::new(home).join("auth.json"))
            .into_iter()
            .collect();
        Self { refused }
    }

    fn is_refused(&self, p: &Path) -> bool {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_ascii_lowercase());
        let p = lower(p);
        NEVER_READ.iter().any(|suffix| p.ends_with(suffix))
            || self.refused.iter().any(|r| lower(r) == p)
    }

    fn check_credentials(&self, p: &Path) -> io::Result<()> {
        let resolved = std::fs::canonicalize(p);
        let refused = self.is_refused(p)
            || resolved.as_deref().is_ok_and(|r| self.is_refused(r))
            || self
                .refused
                .iter()
                .filter_map(|r| std::fs::canonicalize(r).ok())
                .any(|r| resolved.as_deref().is_ok_and(|p| p == r));
        if refused {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} holds stored login credentials, which Fusor never reads",
                    p.display()
                ),
            ));
        }
        Ok(())
    }

    fn regular(&self, p: &Path, cap: u64, before_open: impl FnOnce()) -> io::Result<std::fs::File> {
        self.check_credentials(p)?;
        before_open();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(p)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other(NotBounded::NotRegular));
        }
        if meta.len() > cap {
            return Err(io::Error::other(NotBounded::TooLarge(cap)));
        }
        Ok(file)
    }

    // The hooks let tests replace the path and grow the file at exact points.
    fn bounded(
        &self,
        p: &Path,
        cap: u64,
        before_open: impl FnOnce(),
        after_check: impl FnOnce(),
    ) -> io::Result<Vec<u8>> {
        let file = self.regular(p, cap, before_open)?;
        after_check();
        let mut bytes = Vec::new();
        file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > cap {
            return Err(io::Error::other(NotBounded::TooLarge(cap)));
        }
        Ok(bytes)
    }
}

impl ReadFs for StdFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.check_credentials(p)?;
        std::fs::read(p)
    }

    fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
        self.bounded(p, cap, || {}, || {})
    }

    fn open_bounded(&self, p: &Path, cap: u64) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(self.regular(p, cap, || {})?.take(cap)))
    }

    fn exists(&self, p: &Path) -> bool {
        p.exists()
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(p)?
            .map(|entry| entry.map(|e| e.path()))
            .collect()
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(p)
    }

    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        if std::fs::symlink_metadata(p)?.file_type().is_symlink() {
            std::fs::read_link(p).map(Some)
        } else {
            Ok(None)
        }
    }

    fn is_dir(&self, p: &Path) -> bool {
        p.is_dir()
    }
}

/// Wraps another `ReadFs` and logs every path passed to it, for tests that check what
/// a load touched.
#[cfg(any(test, feature = "test-util"))]
pub struct RecordingFs {
    inner: Box<dyn ReadFs>,
    touched: std::sync::Mutex<Vec<PathBuf>>,
}

#[cfg(any(test, feature = "test-util"))]
impl RecordingFs {
    pub fn new(inner: impl ReadFs + 'static) -> Self {
        Self {
            inner: Box::new(inner),
            touched: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Every path touched so far, in order.
    pub fn touched(&self) -> Vec<PathBuf> {
        self.touched.lock().unwrap().clone()
    }

    fn log(&self, p: &Path) {
        self.touched.lock().unwrap().push(p.to_path_buf());
    }
}

#[cfg(any(test, feature = "test-util"))]
impl ReadFs for RecordingFs {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.log(p);
        self.inner.read(p)
    }

    fn open_bounded(&self, p: &Path, cap: u64) -> io::Result<Box<dyn Read>> {
        self.log(p);
        self.inner.open_bounded(p, cap)
    }

    fn exists(&self, p: &Path) -> bool {
        self.log(p);
        self.inner.exists(p)
    }

    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.log(p);
        self.inner.read_dir(p)
    }

    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.log(p);
        self.inner.canonicalize(p)
    }

    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        self.log(p);
        self.inner.read_link(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.log(p);
        self.inner.is_dir(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    fn fifo(path: &Path) {
        assert!(
            std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn a_second_read_of_a_path_gets_the_first_reads_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let fs = StdFs::new(&BTreeMap::new());
        let once = OnceFs::new(&fs);
        fs::write(&file, b"old").unwrap();
        assert_eq!(once.read_bounded(&file, 10).unwrap(), b"old");
        fs::write(&file, b"new").unwrap();
        assert_eq!(once.read(&file).unwrap(), b"old");
        assert_eq!(once.read_bounded(&file, 10).unwrap(), b"old");
        assert_eq!(OnceFs::new(&fs).read(&file).unwrap(), b"new");
    }

    #[test]
    fn a_second_read_of_a_path_gets_the_first_reads_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let fs = StdFs::new(&BTreeMap::new());
        let once = OnceFs::new(&fs);
        let missing = once.read(&file).unwrap_err();
        fs::write(&file, b"data").unwrap();
        let again = once.read_bounded(&file, 10).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::NotFound);
        assert_eq!(again.to_string(), missing.to_string());
        let once = OnceFs::new(&fs);
        assert!(NotBounded::is(&once.read_bounded(&file, 2).unwrap_err()));
        fs::write(&file, b"").unwrap();
        let err = once.read(&file).unwrap_err();
        assert!(NotBounded::is(&err));
        assert_eq!(err.to_string(), "larger than 2 bytes");
    }

    fn within_limit(check: impl FnOnce(&Path) + Send + 'static) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            check(&file);
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_settings_file_swapped_for_a_fifo_before_the_open_cannot_block() {
        for link in [false, true] {
            within_limit(move |file| {
                let target = file.with_extension("target");
                fs::write(&target, "{}").unwrap();
                if link {
                    symlink(&target, file).unwrap();
                } else {
                    fs::rename(&target, file).unwrap();
                }
                let swap = || {
                    fs::remove_file(file).unwrap();
                    if link {
                        let pipe = file.with_extension("fifo");
                        fifo(&pipe);
                        symlink(pipe, file).unwrap();
                    } else {
                        fifo(file);
                    }
                };
                let fs = StdFs::new(&BTreeMap::new());
                let err = fs.bounded(file, 10, swap, || {}).unwrap_err();
                assert_eq!(err.to_string(), "not a regular file");
            });
        }
    }

    #[test]
    fn a_settings_file_that_grows_after_the_check_is_still_refused() {
        within_limit(|file| {
            let f = fs::File::create(file).unwrap();
            f.set_len(1 << 20).unwrap();
            let grow = || f.set_len((1 << 20) + 1).unwrap();
            let fs = StdFs::new(&BTreeMap::new());
            let err = fs.bounded(file, 1 << 20, || {}, grow).unwrap_err();
            assert_eq!(err.to_string(), "larger than 1 MiB");
        });
    }

    #[test]
    fn the_error_of_a_bounded_read_names_its_own_cap() {
        within_limit(|file| {
            fs::write(file, [b' '; 11]).unwrap();
            let fs = StdFs::new(&BTreeMap::new());
            let err = fs.bounded(file, 10, || {}, || {}).unwrap_err();
            assert_eq!(err.to_string(), "larger than 10 bytes");
            assert!(NotBounded::is(&err));
            // The trait's own default, which a tree read from a commit uses.
            let err = RecordingFs::new(fs.clone())
                .read_bounded(file, 10)
                .unwrap_err();
            assert_eq!(err.to_string(), "larger than 10 bytes");
            assert_eq!(
                NotBounded::TooLarge(2 << 20).to_string(),
                "larger than 2 MiB"
            );
            let missing = fs.read_bounded(&file.with_extension("none"), 10);
            assert!(!NotBounded::is(&missing.unwrap_err()));
        });
    }

    #[test]
    fn a_bounded_read_judges_what_it_opened_and_not_what_was_there_before() {
        within_limit(|file| {
            fifo(file);
            let swap = || {
                fs::remove_file(file).unwrap();
                fs::write(file, "{}").unwrap();
            };
            let fs = StdFs::new(&BTreeMap::new());
            assert_eq!(fs.bounded(file, 10, swap, || {}).unwrap(), b"{}");
        });
    }
}
