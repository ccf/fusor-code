//! Replacing a file's contents without ever truncating it in place.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `content` to `target`. An existing file (`mode` is its permission bits) is
/// replaced through a temporary file in the same directory renamed over it, so a failure
/// at any point leaves the original byte for byte. A new file (`mode` is `None`) is created
/// in place and removed if writing it fails. Returns the metadata of the
/// file as written.
pub(crate) fn replace_file(
    target: &Path,
    content: &[u8],
    mode: Option<u32>,
) -> io::Result<Metadata> {
    replace_with(target, mode, |f| io::Write::write_all(f, content))
}

fn replace_with(
    target: &Path,
    mode: Option<u32>,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<Metadata> {
    replace_with_sync(target, mode, fill, sync_dir)
}

/// [`replace_with`], with the directory sync as a seam tests can fail.
fn replace_with_sync(
    target: &Path,
    mode: Option<u32>,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Metadata> {
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("the path names no file"))?;
    let Some(mode) = mode else {
        return create_new(target, dir, fill, sync_dir);
    };
    refuse_link(target)?;
    let (tmp, mut file) = create_temp(dir, &name.to_string_lossy())?;
    let result = (|| {
        fill(&mut file)?;
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()?;
        let meta = file.metadata()?;
        // Checked again just before the move; `rename` replaces a link rather than
        // following it, so a link planted in between is never written through.
        refuse_link(target)?;
        fs::rename(&tmp, target)?;
        Ok(meta)
    })();
    match result {
        // Best-effort: the file's fsync made the data durable and the name is visible.
        Ok(_) => drop(sync_dir(dir)),
        Err(_) => drop(fs::remove_file(&tmp)),
    }
    result
}

/// A new file has no original to protect: it is created at `target` itself with
/// `O_CREAT | O_EXCL | O_NOFOLLOW`, so an existing name, link or not, is refused, and it is
/// removed again if writing it fails.
fn create_new(
    target: &Path,
    dir: &Path,
    fill: impl FnOnce(&mut File) -> io::Result<()>,
    sync_dir: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<Metadata> {
    let mut file = open_new(target)?;
    let result = (|| {
        fill(&mut file)?;
        file.sync_all()?;
        file.metadata()
    })();
    match result {
        // Best-effort: the file's fsync made the data durable and the name is visible.
        Ok(_) => drop(sync_dir(dir)),
        Err(_) => drop(fs::remove_file(target)),
    }
    result
}

/// Flushes `dir`'s entries to disk, so a new or renamed name survives a crash.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// An error if `target` is a symbolic link or not a regular file.
fn refuse_link(target: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(target)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::other(
            "the file is a symbolic link; not replaced",
        ));
    }
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(())
}

/// A new, empty temporary file next to the target.
fn create_temp(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.fusor-tmp-{}-{n}", std::process::id()));
        match open_new(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Creates `p` with `O_CREAT | O_EXCL | O_NOFOLLOW`, mode 0o666 less the umask.
fn open_new(p: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o666)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("fusor-tmp"))
            .collect()
    }

    #[test]
    fn a_failed_write_leaves_the_original_byte_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("a.txt");
        fs::write(&target, b"original contents\n").unwrap();
        let err = replace_with(&target, Some(0o644), |f| {
            f.write_all(b"half of the new")?;
            Err(io::Error::other("disk full"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "disk full");
        assert_eq!(fs::read(&target).unwrap(), b"original contents\n");
        assert!(
            leftovers(tmp.path()).is_empty(),
            "{:?}",
            leftovers(tmp.path())
        );
    }

    #[test]
    fn mode_is_kept_and_a_new_file_gets_the_default() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("run.sh");
        fs::write(&target, b"old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
        let meta = replace_file(&target, b"new", Some(0o750)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(meta.len(), 3);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
            0o750
        );

        let fresh = tmp.path().join("fresh.txt");
        replace_file(&fresh, b"x", None).unwrap();
        let mode = fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        // 0o666 less the umask: never executable, always owner-writable.
        assert_eq!(mode & 0o111, 0);
        assert_eq!(mode & 0o600, 0o600);
        assert!(leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn a_symlink_target_is_refused_and_a_new_file_never_replaces_one() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real.txt");
        fs::write(&real, b"real").unwrap();
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(replace_file(&link, b"new", Some(0o644)).is_err());
        // A new file whose name a link took since the check: the link is not replaced.
        assert!(replace_file(&link, b"new", None).is_err());
        assert_eq!(fs::read(&real).unwrap(), b"real");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(leftovers(tmp.path()).is_empty());
    }

    #[test]
    fn a_failed_new_file_leaves_nothing_and_an_existing_name_is_never_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let fresh = tmp.path().join("fresh.txt");
        let err = replace_with(&fresh, None, |f| {
            f.write_all(b"partial")?;
            Err(io::Error::other("disk full"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "disk full");
        assert!(fs::symlink_metadata(&fresh).is_err());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);

        // A caller expecting a new file finds the name taken: refused, untouched.
        let taken = tmp.path().join("taken.txt");
        fs::write(&taken, b"theirs").unwrap();
        let err = replace_file(&taken, b"mine", None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&taken).unwrap(), b"theirs");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_new_file_is_created_in_place_without_a_temporary() {
        let tmp = tempfile::tempdir().unwrap();
        let fresh = tmp.path().join("fresh.txt");
        let mut seen = Vec::new();
        replace_with(&fresh, None, |f| {
            // While the content is written, the target itself is the only entry.
            seen = fs::read_dir(tmp.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            f.write_all(b"x")
        })
        .unwrap();
        assert_eq!(seen, ["fresh.txt"]);
        assert_eq!(fs::read(&fresh).unwrap(), b"x");
    }

    #[test]
    fn a_failed_directory_sync_after_the_commit_point_keeps_the_write() {
        let tmp = tempfile::tempdir().unwrap();
        let fail = |_: &Path| Err(io::Error::other("dir sync failed"));

        let fresh = tmp.path().join("fresh.txt");
        let meta = replace_with_sync(&fresh, None, |f| f.write_all(b"new file"), fail).unwrap();
        assert_eq!(meta.len(), 8);
        assert_eq!(fs::read(&fresh).unwrap(), b"new file");

        let old = tmp.path().join("old.txt");
        fs::write(&old, b"before").unwrap();
        let meta = replace_with_sync(&old, Some(0o644), |f| f.write_all(b"after!!"), fail).unwrap();
        assert_eq!(meta.len(), 7);
        assert_eq!(fs::read(&old).unwrap(), b"after!!");
        assert!(
            leftovers(tmp.path()).is_empty(),
            "{:?}",
            leftovers(tmp.path())
        );
    }
}
