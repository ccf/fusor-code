//! Replacing a file's contents without ever truncating it in place.

use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `content` to `target` through a temporary file in the same directory, then moves
/// it into place, so a failure at any point leaves the original byte for byte. `mode` is
/// the original's permission bits, or `None` for a new file. Returns the metadata of the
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
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("the path names no file"))?;
    if mode.is_some() {
        refuse_link(target)?;
    }
    let (tmp, mut file) = create_temp(dir, &name.to_string_lossy())?;
    let result = (|| {
        fill(&mut file)?;
        if let Some(mode) = mode {
            file.set_permissions(Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        let meta = file.metadata()?;
        if mode.is_some() {
            // Checked again just before the move; `rename` replaces a link rather than
            // following it, so a link planted in between is never written through.
            refuse_link(target)?;
            fs::rename(&tmp, target)?;
        } else {
            // `link` fails if the name exists, link or not, so a new file never replaces
            // anything made since the check.
            fs::hard_link(&tmp, target)?;
            fs::remove_file(&tmp)?;
        }
        File::open(dir)?.sync_all()?;
        Ok(meta)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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

/// A new, empty temporary file next to the target: `O_CREAT | O_EXCL | O_NOFOLLOW`, mode
/// 0o666 less the umask.
fn create_temp(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.fusor-tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o666)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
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
}
