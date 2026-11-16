//! The file a file-changing call acts on, read before it runs so a view can show the change.

use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

/// The largest file Edit and apply_patch load, and the most a preview reads.
pub const MAX_FILE_BYTES: u64 = 16 << 20;

/// The text of `p` for a preview: `None` unless it is a regular file of at most
/// [`MAX_FILE_BYTES`] bytes of UTF-8. A FIFO or device is never read: its type is checked
/// before opening, and the open does not wait, so one swapped in after the check is refused
/// too.
pub fn file_before(p: &Path) -> Option<String> {
    if !std::fs::metadata(p).ok()?.is_file() {
        return None;
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(p)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    use super::*;

    #[test]
    fn reads_only_a_bounded_regular_text_file() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("a.txt");
        std::fs::write(&text, "a\n").unwrap();
        assert_eq!(file_before(&text).as_deref(), Some("a\n"));
        assert_eq!(file_before(&dir.path().join("missing")), None);
        assert_eq!(file_before(dir.path()), None);
        let binary = dir.path().join("b.bin");
        std::fs::write(&binary, [0xff, 0xfe]).unwrap();
        assert_eq!(file_before(&binary), None);
        let big = dir.path().join("big.txt");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert_eq!(file_before(&big), None);
        // A FIFO, directly or through a link, is refused without blocking.
        let fifo = dir.path().join("pipe");
        let c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        assert_eq!(file_before(&fifo), None);
        assert_eq!(file_before(&link), None);
        assert_eq!(file_before(Path::new("/dev/zero")), None);
    }
}
