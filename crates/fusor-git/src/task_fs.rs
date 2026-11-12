//! Harness writes under the tasks root (Rulings 71 and 76).
//!
//! A sidekick, or an acceptance command it can influence, can write its own task directory
//! before the harness writes there. So every path is walked from the tasks root, opened once as
//! a canonical [`TasksRoot`] (Ruling 76), one component at a time with `O_NOFOLLOW`: a link anywhere below the
//! root refuses the operation, and so does a path that is not under the root. Every directory
//! the harness creates is made with `mkdirat` and fails if the name exists, and every file it
//! writes is opened with `O_CREAT | O_EXCL | O_NOFOLLOW`. A planted file or link refuses the
//! write. Directories are mode 0700 and files 0600.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

fn cstr(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
}

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// Opens `path` as a directory; its last component must not be a link.
fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let c = cstr(path.as_os_str().as_bytes())?;
    // SAFETY: `c` is a valid NUL-terminated string and the flags open no file for writing.
    let fd = check(unsafe { libc::open(c.as_ptr(), DIR_FLAGS) })?;
    // SAFETY: `fd` was just returned by `open` and is owned by nothing else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens `name` under `parent` as a directory, refusing a link.
fn open_dir_at(parent: &OwnedFd, name: &[u8]) -> io::Result<OwnedFd> {
    let c = cstr(name)?;
    // SAFETY: as in `open_dir`, relative to a descriptor we own.
    let fd = check(unsafe { libc::openat(parent.as_raw_fd(), c.as_ptr(), DIR_FLAGS) })?;
    // SAFETY: as in `open_dir`.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A single plain name: no separator, and not `.`, `..` or empty.
fn single_name(name: &[u8]) -> io::Result<()> {
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{:?} is not a single path component",
                String::from_utf8_lossy(name)
            ),
        ));
    }
    Ok(())
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// The tasks root, opened: its canonical path and an open descriptor on it. The only way to
/// make one is [`TasksRoot::open`], so every harness write under the tasks root starts from a
/// canonical path, and callers build session, task and gate paths from [`TasksRoot::path`].
/// It guarantees only canonical form and that the root is a directory; Ruling 76's placement
/// checks are the caller's.
#[derive(Debug, Clone)]
pub struct TasksRoot {
    path: PathBuf,
    fd: Arc<OwnedFd>,
}

impl TasksRoot {
    /// Canonicalises `path`, which must name an existing directory, and opens it.
    pub fn open(path: &Path) -> io::Result<TasksRoot> {
        let canonical = path.canonicalize()?;
        let fd = open_dir(&canonical)?;
        Ok(TasksRoot {
            path: canonical,
            fd: Arc::new(fd),
        })
    }

    /// The canonical path of the root.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Opens `dir` by walking from the root's descriptor: `dir` must lie under the root's
/// canonical path, and each component below it is opened with `O_NOFOLLOW`. A link at any
/// component refuses the walk.
fn open_under(root: &TasksRoot, dir: &Path) -> io::Result<OwnedFd> {
    let rel = dir.strip_prefix(&root.path).map_err(|_| {
        invalid(format!(
            "{} is not under the tasks root {}",
            dir.display(),
            root.path.display()
        ))
    })?;
    let mut at = root.fd.try_clone()?;
    for c in rel.components() {
        let Component::Normal(name) = c else {
            return Err(invalid(format!(
                "{} is not a plain path under {}",
                dir.display(),
                root.path.display()
            )));
        };
        at = open_dir_at(&at, name.as_bytes())?;
    }
    Ok(at)
}

/// Creates `parent/name` with `mkdirat`, mode 0700. `parent` is opened by walking from `root`
/// with `O_NOFOLLOW` at every component. Fails if `name` exists in
/// any form, link included, if any directory from `root` down to `parent` is a link, or if
/// `parent` is not under `root`.
pub fn create_private_dir(root: &TasksRoot, parent: &Path, name: &str) -> io::Result<PathBuf> {
    single_name(name.as_bytes())?;
    let dir = open_under(root, parent)?;
    let c = cstr(name.as_bytes())?;
    // SAFETY: `c` is NUL-terminated and `dir` is an open directory descriptor.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) })?;
    // The umask may have cleared bits; set the mode on the directory just made, by descriptor.
    let made = open_dir_at(&dir, name.as_bytes())?;
    // SAFETY: `made` is an open descriptor we own.
    check(unsafe { libc::fchmod(made.as_raw_fd(), 0o700) })?;
    Ok(parent.join(name))
}

/// Writes `bytes` to a new file `dir/rel`, mode 0600, as [`create_new`] makes it.
pub fn write_new(root: &TasksRoot, dir: &Path, rel: &Path, bytes: &[u8]) -> io::Result<()> {
    create_new(root, dir, rel)?.write_all(bytes)
}

/// Creates a new file `dir/rel`, mode 0600, and returns it open for reading and writing. `dir`
/// is opened by walking from `root`, and it and every directory in `rel` are opened with
/// `O_NOFOLLOW`, and the file with `O_CREAT | O_EXCL | O_NOFOLLOW`, so an existing name or a
/// link anywhere below the root refuses it. `rel` must be relative with plain components;
/// missing directories are not created. The returned file is the one made, never one a
/// process planted in its place.
pub fn create_new(root: &TasksRoot, dir: &Path, rel: &Path) -> io::Result<File> {
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let f = open_at(root, dir, rel, flags)?;
    // SAFETY: `f` holds an open descriptor.
    check(unsafe { libc::fchmod(f.as_raw_fd(), 0o600) })?;
    Ok(f)
}

/// Opens the existing file `dir/rel` read-only, walking from `root` with `O_NOFOLLOW` at
/// every component as [`create_new`] does, so a link anywhere below the root refuses it.
pub fn open_read(root: &TasksRoot, dir: &Path, rel: &Path) -> io::Result<File> {
    open_at(
        root,
        dir,
        rel,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )
}

/// Opens `dir/rel` with `flags` (mode 0600 if it creates), walking from `root`.
fn open_at(root: &TasksRoot, dir: &Path, rel: &Path, flags: libc::c_int) -> io::Result<File> {
    let mut names = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => names.push(n.as_bytes()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is not a plain relative path", rel.display()),
                ));
            }
        }
    }
    let Some((file, parents)) = names.split_last() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty path"));
    };
    let mut at = open_under(root, dir)?;
    for p in parents {
        at = open_dir_at(&at, p)?;
    }
    let c = cstr(file)?;
    // SAFETY: `c` is NUL-terminated and `at` is an open directory descriptor; the mode argument
    // is passed as the variadic `c_uint` that `openat` reads with `O_CREAT`.
    let fd =
        check(unsafe { libc::openat(at.as_raw_fd(), c.as_ptr(), flags, 0o600 as libc::c_uint) })?;
    // SAFETY: `fd` was just returned by `openat` and is owned by nothing else.
    Ok(unsafe { File::from_raw_fd(fd) })
}
