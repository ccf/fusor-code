//! Harness writes under the tasks root (Rulings 71 and 76).
//!
//! A sidekick, or an acceptance command it can influence, can write its own task directory
//! before the harness writes there. So every path is walked from the tasks root, opened once as
//! a canonical [`TasksRoot`] (Ruling 76), one component at a time with `O_NOFOLLOW`: a link anywhere below the
//! root refuses the operation, and so does a path that is not under the root. Every directory
//! the harness creates is made with `mkdirat` and fails if the name exists, and every file it
//! writes is opened with `O_CREAT | O_EXCL | O_NOFOLLOW`. A planted file or link refuses the
//! write. Directories are mode 0700 and files 0600.
//!
//! Removal walks the same way (Ruling S29): [`remove_tree`] opens the parent from the root's
//! descriptor and removes depth-first by descriptor, unlinking every link it meets as a link.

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
    /// Canonicalises `path`, which must name an existing directory, and opens it. The
    /// directory opened must have the device and inode the canonical path had when it was
    /// checked, so nothing swapped in between is taken for the root.
    pub fn open(path: &Path) -> io::Result<TasksRoot> {
        Self::open_checked(path, &|| {})
    }

    /// [`TasksRoot::open`], calling `hook` between the check and the open.
    #[cfg(any(test, feature = "test-util"))]
    pub fn open_with_hook(path: &Path, hook: &dyn Fn()) -> io::Result<TasksRoot> {
        Self::open_checked(path, hook)
    }

    fn open_checked(path: &Path, hook: &dyn Fn()) -> io::Result<TasksRoot> {
        use std::os::unix::fs::MetadataExt;
        let canonical = path.canonicalize()?;
        let checked = std::fs::metadata(&canonical)?;
        hook();
        // The descriptor must be the directory just checked (Ruling S29): a directory renamed
        // into its place, or a link put in place of a directory above it, is refused.
        let opened = File::from(open_dir(&canonical)?);
        let held = opened.metadata()?;
        if (held.dev(), held.ino()) != (checked.dev(), checked.ino()) {
            return Err(io::Error::other(format!(
                "the tasks root {} changed while it was opened",
                canonical.display()
            )));
        }
        Ok(TasksRoot {
            path: canonical,
            fd: Arc::new(OwnedFd::from(opened)),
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
    open_under_with(root, dir, &|_, _| {})
}

/// [`open_under`], calling `hook` with each directory's path before it is opened. A link met
/// is named as one in the error.
fn open_under_with(root: &TasksRoot, dir: &Path, hook: Hook) -> io::Result<OwnedFd> {
    let rel = dir.strip_prefix(&root.path).map_err(|_| {
        invalid(format!(
            "{} is not under the tasks root {}",
            dir.display(),
            root.path.display()
        ))
    })?;
    let mut at = root.fd.try_clone()?;
    let mut at_path = root.path.clone();
    for c in rel.components() {
        let Component::Normal(name) = c else {
            return Err(invalid(format!(
                "{} is not a plain path under {}",
                dir.display(),
                root.path.display()
            )));
        };
        let path = at_path.join(name);
        hook(RemoveStep::Open, &path);
        at = open_dir_at(&at, name.as_bytes())
            .map_err(|e| name_link(&at, name.as_bytes(), &path, e))?;
        at_path = path;
    }
    Ok(at)
}

/// `e`, from opening `parent/name` as a directory, reworded when `name` is a link.
fn name_link(parent: &OwnedFd, name: &[u8], path: &Path, e: io::Error) -> io::Error {
    if !matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) || !is_link(parent, name) {
        return e;
    }
    io::Error::new(
        e.kind(),
        format!("{} is a link, which is never followed", path.display()),
    )
}

/// Whether `parent/name` is a symbolic link itself.
fn is_link(parent: &OwnedFd, name: &[u8]) -> bool {
    let Ok(c) = cstr(name) else {
        return false;
    };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `c` is NUL-terminated, `parent` is an open descriptor and `st` has room for a
    // `stat`, which `fstatat` fills on success.
    let ret = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            c.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    // SAFETY: `fstatat` returned 0, so it filled `st`.
    ret == 0 && (unsafe { st.assume_init() }.st_mode & libc::S_IFMT) == libc::S_IFLNK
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

/// A point [`remove_tree_with_hook`] calls its hook at, with the path of the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveStep {
    /// Before the entry at the path is opened as a directory: each component of the parent
    /// on the way down from the root, then each entry of the tree.
    Open,
    /// After the directory at the path was emptied, before it is removed.
    RemoveDir,
}

type Hook<'a> = &'a dyn Fn(RemoveStep, &Path);

/// Removes `parent/name` and everything below it (Ruling S29). `parent` is opened by walking
/// from the root's descriptor with `O_NOFOLLOW` at every component, as every write under the
/// root is, so a link anywhere from the root down to `parent` refuses the removal. Then `name`
/// is removed depth-first through `openat(O_DIRECTORY | O_NOFOLLOW)`, `unlinkat` and
/// `unlinkat(AT_REMOVEDIR)`: a link met anywhere, `name` included, is unlinked as a link and
/// never followed, even one swapped in for a directory while the walk runs. A missing `name`
/// is removed already.
pub fn remove_tree(root: &TasksRoot, parent: &Path, name: &str) -> io::Result<()> {
    remove(root, parent, name, &|_, _| {})
}

/// [`remove_tree`] of `path`'s last component under its parent. `path` must end in a plain
/// name.
pub fn remove_tree_at(root: &TasksRoot, path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Err(invalid(format!(
            "{} names no directory to remove",
            path.display()
        )));
    };
    remove_tree(root, parent, name)
}

/// [`remove_tree`] with a test hook, called at each [`RemoveStep`].
#[cfg(any(test, feature = "test-util"))]
pub fn remove_tree_with_hook(
    root: &TasksRoot,
    parent: &Path,
    name: &str,
    hook: &dyn Fn(RemoveStep, &Path),
) -> io::Result<()> {
    remove(root, parent, name, hook)
}

fn remove(root: &TasksRoot, parent: &Path, name: &str, hook: Hook) -> io::Result<()> {
    single_name(name.as_bytes())?;
    let dir = open_under_with(root, parent, hook)?;
    remove_entry(&dir, &parent.join(name), name.as_bytes(), hook)
}

/// Same no-follow cleanup for a temporary bare repo under a pinned directory.
pub(crate) fn remove_scratch(parent: &OwnedFd, name: &str) -> io::Result<()> {
    single_name(name.as_bytes())?;
    remove_entry(parent, Path::new(name), name.as_bytes(), &|_, _| {})
}

/// Opening flags for a directory being removed: as [`DIR_FLAGS`], and never blocking on a
/// FIFO swapped in for it.
const REMOVE_FLAGS: libc::c_int = DIR_FLAGS | libc::O_NONBLOCK;

/// A directory being emptied: its open descriptor, its name in its parent, and the children
/// still to remove.
struct Frame {
    fd: OwnedFd,
    name: CString,
    children: Vec<std::ffi::OsString>,
}

/// Removes `name` under the open directory `dir` (whose entry is at `path`), and everything
/// below it. A name that is gone already is removed. The walk keeps its directories on a heap
/// stack, not the thread's: a tree nested deeper than the stack could follow is removed, or
/// fails with an error once descriptors run out, and never overflows it.
fn remove_entry(dir: &OwnedFd, path: &Path, name: &[u8], hook: Hook) -> io::Result<()> {
    let mut path = path.to_path_buf();
    let c = cstr(name)?;
    let Some(fd) = open_entry(dir, &c, &path, hook)? else {
        return Ok(());
    };
    let mut stack = vec![frame(fd, c)?];
    while let Some(top) = stack.last_mut() {
        if let Some(child) = top.children.pop() {
            let c = cstr(child.as_bytes())?;
            path.push(&child);
            match open_entry(&top.fd, &c, &path, hook)? {
                Some(fd) => stack.push(frame(fd, c)?),
                None => {
                    path.pop();
                }
            }
            continue;
        }
        let Some(Frame { fd, name, .. }) = stack.pop() else {
            unreachable!("the stack has a top")
        };
        drop(fd);
        let parent = stack.last().map_or(dir, |f| &f.fd);
        hook(RemoveStep::RemoveDir, &path);
        match unlink_at(parent, &name, libc::AT_REMOVEDIR) {
            // Swapped for a link or a file since it was opened: that is unlinked as it is. The
            // directory emptied is wherever it was moved to, and nothing in it is followed.
            Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => unlink_at(parent, &name, 0),
            r => r,
        }?;
        path.pop();
    }
    Ok(())
}

/// A frame for the directory just opened as `fd`, named `name` in its parent. Its children
/// are taken from the end, so they are listed in reverse to be removed in directory order.
fn frame(fd: OwnedFd, name: CString) -> io::Result<Frame> {
    let mut children = read_names(&fd)?;
    children.reverse();
    Ok(Frame { fd, name, children })
}

/// Opens `name` under `dir` (whose entry is at `path`) to be emptied. `None` when there is
/// nothing to descend into: the name was gone already, or it was not a directory and was
/// unlinked as it is.
fn open_entry(
    dir: &OwnedFd,
    name: &CString,
    path: &Path,
    hook: Hook,
) -> io::Result<Option<OwnedFd>> {
    hook(RemoveStep::Open, path);
    // SAFETY: `name` is NUL-terminated and `dir` is an open directory descriptor.
    match check(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), REMOVE_FLAGS) }) {
        // SAFETY: `fd` was just returned by `openat` and is owned by nothing else.
        Ok(fd) => Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) })),
        // A link (`ELOOP`; `ENOTDIR` on some systems) or anything else that is not a
        // directory: unlinked as it is.
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            unlink_at(dir, name, 0).map(|()| None)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `unlinkat(dir, name, flags)`; a name that is gone already is removed.
fn unlink_at(dir: &OwnedFd, name: &CString, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: `name` is NUL-terminated and `dir` is an open directory descriptor.
    match check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r.map(drop),
    }
}

/// The names in the open directory `dir`, without `.` and `..`.
fn read_names(dir: &OwnedFd) -> io::Result<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStringExt;
    // `fdopendir` takes the descriptor over, and `closedir` closes it: hand it a duplicate.
    let dup = dir.try_clone()?;
    // SAFETY: `dup` is an open directory descriptor; on success the stream owns it.
    let stream = unsafe { libc::fdopendir(dup.as_raw_fd()) };
    if stream.is_null() {
        return Err(io::Error::last_os_error());
    }
    std::mem::forget(dup);
    // SAFETY: `fdopendir` succeeded; the stream is reset to the start of the directory, as
    // the duplicate shares its offset with `dir`, which may have been read before.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let result = loop {
        // SAFETY: `errno` is thread-local; it is cleared so the end of the stream can be told
        // from an error.
        unsafe { *errno() = 0 };
        // SAFETY: `stream` is a valid open stream.
        let ent = unsafe { libc::readdir(stream) };
        if ent.is_null() {
            // SAFETY: as above.
            let err = unsafe { *errno() };
            break if err == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(err))
            };
        }
        // SAFETY: `ent` points at a valid entry whose `d_name` is NUL-terminated, until the
        // next `readdir` on this stream.
        let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(std::ffi::OsString::from_vec(name.to_vec()));
        }
    };
    // SAFETY: `stream` is open and closed only here; it closes the duplicate.
    unsafe { libc::closedir(stream) };
    result.map(|()| names)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn errno() -> *mut libc::c_int {
    // SAFETY: returns the calling thread's `errno`.
    unsafe { libc::__error() }
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn errno() -> *mut libc::c_int {
    // SAFETY: returns the calling thread's `errno`.
    unsafe { libc::__errno_location() }
}

/// The names in `dir`, without `.` and `..`. `dir` is opened by walking from the root's
/// descriptor with `O_NOFOLLOW` at every component, so a link anywhere from the root down to
/// `dir` refuses the listing.
pub fn read_dir_names(root: &TasksRoot, dir: &Path) -> io::Result<Vec<std::ffi::OsString>> {
    read_names(&open_under(root, dir)?)
}
