//! Content-addressed blobs, `sessions/<id>/blobs/<sha256>`, and spill files.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use fusor_protocol::BlobRef;
use sha2::{Digest, Sha256};

use crate::{LiveLock, SessionId, SessionStore, StoreError, create_temp_file, fsync_dir};

impl SessionStore {
    /// Compare content before adding nonces without storing an extra copy.
    pub fn content_digest(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// Stores `bytes` in the locked session under their SHA-256. Storing the same bytes again
    /// is a no-op.
    pub fn put_blob(&self, lock: &LiveLock, bytes: &[u8]) -> Result<BlobRef, StoreError> {
        self.check_lock(lock)?;
        let r = BlobRef {
            sha256: Self::content_digest(bytes),
            len: bytes.len() as u64,
        };
        let dir = self.blobs_dir(lock.id());
        if self.has_blob(&dir, &r)? {
            return Ok(r);
        }
        let (mut file, tmp) = create_temp_file(&dir, ".tmp-")?;
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        self.commit_blob(&dir, &tmp, written, &r)?;
        Ok(r)
    }

    /// A request can only be sent once every referenced input is durable.
    /// An existing same-length file alone does not establish this.
    pub fn put_verified_blob(&self, lock: &LiveLock, bytes: &[u8]) -> Result<BlobRef, StoreError> {
        let r = self.put_blob(lock, bytes)?;
        self.get_blob(lock.id(), &r, None)?;
        Ok(r)
    }

    /// Stores the contents of the file at `path` as a blob, streaming it. The source file is
    /// left in place.
    pub fn put_blob_from_file(&self, lock: &LiveLock, path: &Path) -> Result<BlobRef, StoreError> {
        self.check_lock(lock)?;
        let mut src = File::open(path)?;
        let dir = self.blobs_dir(lock.id());
        let (mut file, tmp) = create_temp_file(&dir, ".tmp-")?;
        let mut hasher = Sha256::new();
        let mut len = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let written = (|| {
            loop {
                let n = match src.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                hasher.update(&buf[..n]);
                file.write_all(&buf[..n])?;
                len += n as u64;
            }
            file.sync_all()
        })();
        let r = BlobRef {
            sha256: hex(&hasher.finalize()),
            len,
        };
        if written.is_ok() && self.has_blob(&dir, &r)? {
            let _ = fs::remove_file(&tmp);
            return Ok(r);
        }
        self.commit_blob(&dir, &tmp, written, &r)?;
        Ok(r)
    }

    /// Reads a blob, or the byte range `range` of it.
    pub fn get_blob(
        &self,
        id: &SessionId,
        r: &BlobRef,
        range: Option<Range<u64>>,
    ) -> Result<Vec<u8>, StoreError> {
        check_address(&r.sha256)?;
        let path = self.blobs_dir(id).join(&r.sha256);
        let file = File::open(&path)?;
        let len = file.metadata()?.len();
        if len != r.len {
            return Err(StoreError::Corrupt(format!(
                "{}: length {len}, expected {}",
                path.display(),
                r.len
            )));
        }
        let Range { start, end } = range.clone().unwrap_or(0..len);
        if start > end || end > len {
            return Err(StoreError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("range {start}..{end} is outside blob of length {len}"),
            )));
        }
        let mut buf = vec![0u8; (end - start) as usize];
        file.read_exact_at(&mut buf, start)?;
        if range.is_none() && hex(&Sha256::digest(&buf)) != r.sha256 {
            return Err(StoreError::Corrupt(format!(
                "{}: contents do not match their address",
                path.display()
            )));
        }
        Ok(buf)
    }

    /// Creates a new, empty mode 0600 file under the locked session's `spill/`.
    pub fn spill_file(&self, lock: &LiveLock) -> Result<(File, PathBuf), StoreError> {
        self.check_lock(lock)?;
        Ok(create_temp_file(
            &self.session_dir(lock.id()).join("spill"),
            "",
        )?)
    }

    fn blobs_dir(&self, id: &SessionId) -> PathBuf {
        self.session_dir(id).join("blobs")
    }

    fn has_blob(&self, dir: &Path, r: &BlobRef) -> io::Result<bool> {
        match fs::metadata(dir.join(&r.sha256)) {
            Ok(m) => Ok(m.len() == r.len),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Renames a fully written temporary file to the blob's address, or removes it on error.
    fn commit_blob(
        &self,
        dir: &Path,
        tmp: &Path,
        written: io::Result<()>,
        r: &BlobRef,
    ) -> Result<(), StoreError> {
        let result = written.and_then(|()| fs::rename(tmp, dir.join(&r.sha256)));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
        fsync_dir(dir)?;
        Ok(())
    }
}

/// A blob address must be a lowercase SHA-256 hex digest, which also keeps it inside `blobs/`.
fn check_address(sha256: &str) -> Result<(), StoreError> {
    if sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(StoreError::Corrupt(format!(
            "invalid blob address {sha256:?}"
        )))
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 0xf) as usize] as char);
    }
    s
}
