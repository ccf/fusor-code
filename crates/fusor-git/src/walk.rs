//! Descriptor-relative file access for the capture walk (Spike 17 rule 2, "Opening").
//!
//! The sidekick controls every name, type and byte under the tree, and may change them while
//! the walk runs. So every entry is reached from its parent directory's descriptor, never by a
//! path: `fstatat` with `AT_SYMLINK_NOFOLLOW`, then `openat` with `O_NOFOLLOW`. A regular file is
//! opened `O_NONBLOCK`, so a FIFO swapped in after the `lstat` cannot block the open, and the
//! caller re-checks what it opened with `fstat`.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn cstr(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))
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
const FILE_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC;

/// Whether `e` is the process or system running out of descriptors: not the sidekick's choice,
/// so the capture stops rather than refusing (and keeping the base of) one entry.
pub(crate) fn exhausted(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

/// The kind of a directory entry, from its mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Symlink,
    /// A FIFO, socket or device.
    Other,
}

/// The parts of a `stat` the walk uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stat {
    pub kind: Kind,
    /// Whether the owner's execute bit is set.
    pub owner_exec: bool,
    pub size: u64,
    pub dev: u64,
    pub ino: u64,
    /// The hard-link count.
    pub nlink: u64,
    /// Modification and status-change times, as (seconds, nanoseconds).
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl Stat {
    fn from_raw(st: &libc::stat) -> Stat {
        let fmt = st.st_mode & libc::S_IFMT;
        let kind = if fmt == libc::S_IFREG {
            Kind::File
        } else if fmt == libc::S_IFDIR {
            Kind::Dir
        } else if fmt == libc::S_IFLNK {
            Kind::Symlink
        } else {
            Kind::Other
        };
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        Stat {
            kind,
            owner_exec: st.st_mode & libc::S_IXUSR != 0,
            size: u64::try_from(st.st_size).unwrap_or(0),
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            nlink: st.st_nlink as u64,
            mtime: (st.st_mtime as i64, st.st_mtime_nsec as i64),
            ctime: (st.st_ctime as i64, st.st_ctime_nsec as i64),
        }
    }

    /// Whether `other` is the same file, of the same kind.
    pub fn same_file(&self, other: &Stat) -> bool {
        self.kind == other.kind && self.dev == other.dev && self.ino == other.ino
    }

    /// Whether `other` is the same file, unchanged: same identity, size, mtime and ctime.
    pub fn unchanged(&self, other: &Stat) -> bool {
        self.same_file(other)
            && self.size == other.size
            && self.mtime == other.mtime
            && self.ctime == other.ctime
    }
}

/// `fstat` on an open descriptor.
pub(crate) fn fstat(fd: &impl AsRawFd) -> io::Result<Stat> {
    // SAFETY: `stat` is plain old data, so all zeroes is a valid value to be overwritten.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open descriptor and `st` a valid out pointer.
    check(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) })?;
    Ok(Stat::from_raw(&st))
}

/// An open directory of the tree.
#[derive(Debug)]
pub(crate) struct Dir {
    fd: OwnedFd,
}

#[cfg(test)]
thread_local! {
    // Simulate a different mount ID without changing the entry's device or inode.
    pub(crate) static TEST_MOUNT: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

impl Dir {
    pub(crate) fn fd(&self) -> &OwnedFd {
        &self.fd
    }

    /// Opens the tree's root; its last component must not be a link.
    pub fn open_root(path: &Path) -> io::Result<Dir> {
        let c = cstr(path.as_os_str().as_bytes())?;
        // SAFETY: `c` is NUL-terminated and the flags open nothing for writing.
        let fd = check(unsafe { libc::open(c.as_ptr(), DIR_FLAGS) })?;
        // SAFETY: `fd` was just returned by `open` and is owned by nothing else.
        Ok(Dir {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    pub fn stat(&self) -> io::Result<Stat> {
        fstat(&self.fd)
    }

    /// `lstat` of `name` in this directory.
    pub fn lstat(&self, name: &[u8]) -> io::Result<Stat> {
        let c = cstr(name)?;
        // SAFETY: as in `fstat`.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is NUL-terminated, the descriptor is open and `st` a valid out pointer.
        check(unsafe {
            libc::fstatat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        Ok(Stat::from_raw(&st))
    }

    /// Capture and rule validation check each edge before entering it. On Linux a bind
    /// mount can share the parent's device, but has a different mount ID.
    pub(crate) fn crosses_mount(
        &self,
        name: &[u8],
        root_dev: u64,
        stat: &Stat,
    ) -> io::Result<bool> {
        if stat.dev != root_dev {
            return Ok(true);
        }
        #[cfg(test)]
        if TEST_MOUNT.get() == Some((stat.dev, stat.ino)) {
            return Ok(true);
        }
        #[cfg(target_os = "linux")]
        if let Some(parent) = self.mount_id(c".")? {
            return Ok(self.mount_id(cstr(name)?.as_c_str())? != Some(parent));
        }
        #[cfg(not(target_os = "linux"))]
        let _ = name;
        Ok(false)
    }

    /// Kernels without statx or STATX_MNT_ID leave the device check in force.
    #[cfg(target_os = "linux")]
    fn mount_id(&self, name: &std::ffi::CStr) -> io::Result<Option<u64>> {
        // SAFETY: statx is plain data.
        let mut st: libc::statx = unsafe { std::mem::zeroed() };
        // musl may lack the statx symbol. Call the kernel directly.
        // SAFETY: the descriptor is open, name is NUL-terminated and the
        // output buffer lives for the whole call. statx returns 0 or -1.
        let result = unsafe {
            libc::syscall(
                libc::SYS_statx,
                self.as_raw_fd(),
                name.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
                libc::STATX_MNT_ID,
                &raw mut st,
            )
        };
        match check(result as libc::c_int) {
            Ok(_) => Ok((st.stx_mask & libc::STATX_MNT_ID != 0).then_some(st.stx_mnt_id)),
            Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn openat(&self, name: &[u8], flags: libc::c_int) -> io::Result<OwnedFd> {
        let c = cstr(name)?;
        // SAFETY: `c` is NUL-terminated and the flags open nothing for writing.
        let fd = check(unsafe { libc::openat(self.fd.as_raw_fd(), c.as_ptr(), flags) })?;
        // SAFETY: `fd` was just returned by `openat` and is owned by nothing else.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Opens the subdirectory `name`, refusing a link.
    pub fn open_dir(&self, name: &[u8]) -> io::Result<Dir> {
        Ok(Dir {
            fd: self.openat(name, DIR_FLAGS)?,
        })
    }

    /// Opens `name` for reading, non-blocking and refusing a link. The caller checks with
    /// [`fstat`] that it is the regular file it expected.
    pub fn open_file(&self, name: &[u8]) -> io::Result<File> {
        Ok(File::from(self.openat(name, FILE_FLAGS)?))
    }

    /// The target of the link `name`, as bytes.
    pub fn readlink(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        let c = cstr(name)?;
        let mut buf = vec![0u8; 1024];
        loop {
            // SAFETY: `c` is NUL-terminated and `buf` is writable for `buf.len()` bytes.
            let n = unsafe {
                libc::readlinkat(
                    self.fd.as_raw_fd(),
                    c.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(buf);
            }
            // Possibly truncated: try again with more room.
            if buf.len() >= 1 << 16 {
                return Err(io::Error::other("link target too long"));
            }
            buf.resize(buf.len() * 4, 0);
        }
    }

    /// The names in this directory, without `.` and `..`, sorted by bytes. Reading stops after
    /// `max + 1` names, so a caller that gets more than `max` knows the directory is over its
    /// budget without holding all of it.
    pub fn names(&self, max: usize) -> io::Result<Vec<Vec<u8>>> {
        self.names_while(max, || Ok(()))
    }

    /// Report entries during readdir, including in a single very large directory.
    pub fn names_while(
        &self,
        max: usize,
        mut tick: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<Vec<u8>>> {
        // A fresh descriptor for the listing, so `closedir` owns it and this one stays open.
        let fd = self.openat(b".", DIR_FLAGS)?;
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is an open directory descriptor; on success `closedir` below owns it.
        let dir = unsafe { libc::fdopendir(raw) };
        if dir.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(fd);
        let mut names = Vec::new();
        let result = loop {
            set_errno(0);
            // SAFETY: `dir` is a valid open stream until `closedir`.
            let ent = unsafe { libc::readdir(dir) };
            if ent.is_null() {
                let e = io::Error::last_os_error();
                break if e.raw_os_error() == Some(0) {
                    Ok(())
                } else {
                    Err(e)
                };
            }
            // SAFETY: `ent` points at a valid dirent whose `d_name` is NUL-terminated.
            let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                if let Err(e) = tick() {
                    break Err(e);
                }
                names.push(name.to_vec());
                if names.len() > max {
                    break Ok(());
                }
            }
        };
        // SAFETY: `dir` came from `fdopendir` and is closed once.
        unsafe { libc::closedir(dir) };
        result?;
        names.sort();
        Ok(names)
    }
}

impl AsRawFd for Dir {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }
}

fn set_errno(v: libc::c_int) {
    // SAFETY: the errno location is valid for the calling thread.
    unsafe {
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        {
            *libc::__error() = v;
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            *libc::__errno_location() = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Dir;

    #[test]
    fn a_private_walk_checks_the_device_and_does_not_follow_links() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("file"), "").unwrap();
        std::os::unix::fs::symlink("missing", tmp.path().join("link")).unwrap();
        let dir = Dir::open_root(tmp.path()).unwrap();
        let dev = dir.stat().unwrap().dev;
        for name in [b"file", b"link"] {
            let st = dir.lstat(name).unwrap();
            assert!(!dir.crosses_mount(name, dev, &st).unwrap());
            assert!(dir.crosses_mount(name, dev ^ 1, &st).unwrap());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_ids_detect_a_crossing_even_when_the_devices_match() {
        let root = Dir::open_root(std::path::Path::new("/")).unwrap();
        let Ok(mut st) = root.lstat(b"proc") else {
            return;
        };
        let dev = root.stat().unwrap().dev;
        if st.dev == dev || root.mount_id(c".").unwrap().is_none() {
            return;
        }
        // Simulate a same-device bind mount with /proc's real mount ID.
        st.dev = dev;
        assert!(root.crosses_mount(b"proc", dev, &st).unwrap());
    }

    #[test]
    fn a_listing_stops_one_past_its_budget() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..100 {
            std::fs::write(tmp.path().join(format!("f{i}")), b"").unwrap();
        }
        let d = Dir::open_root(tmp.path()).unwrap();
        assert_eq!(d.names(5).unwrap().len(), 6);
        assert_eq!(d.names(100).unwrap().len(), 100);
    }
}
