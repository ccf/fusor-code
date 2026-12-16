//! The persistent host identifier for ChatGPT sign-in.

use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{random, store};

#[derive(Debug)]
pub(crate) enum HostIdError {
    Malformed { path: PathBuf },
    Io { path: PathBuf, error: io::Error },
    Random,
}

impl fmt::Display for HostIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { path } => write!(f, "{} is not a host identifier", path.display()),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Random => random::RandomError.fmt(f),
        }
    }
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> HostIdError + '_ {
    |error| HostIdError::Io {
        path: path.to_owned(),
        error,
    }
}

fn valid(id: &str) -> bool {
    let Some(uuid) = id.strip_prefix("urn:uuid:") else {
        return false;
    };
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn read(path: &Path) -> Result<String, HostIdError> {
    // The 47th byte is enough to reject any trailing content.
    let mut bytes = Vec::new();
    // Only a regular file is read: a link is not followed and a pipe is not opened.
    if !fs::symlink_metadata(path).map_err(io_at(path))?.is_file() {
        return Err(HostIdError::Malformed {
            path: path.to_owned(),
        });
    }
    File::open(path)
        .and_then(|file| file.take(47).read_to_end(&mut bytes))
        .map_err(io_at(path))?;
    let id = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    std::str::from_utf8(id)
        .ok()
        .filter(|id| valid(id))
        .map(str::to_owned)
        .ok_or_else(|| HostIdError::Malformed {
            path: path.to_owned(),
        })
}

fn new_id() -> Result<String, HostIdError> {
    let mut bytes = random::bytes::<16>().map_err(|_| HostIdError::Random)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

pub(crate) fn load_or_create(fusor_dir: &Path) -> Result<String, HostIdError> {
    let path = store::host_id_path(fusor_dir);
    match read(&path) {
        Err(HostIdError::Io { error, .. }) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(fusor_dir)
        .map_err(io_at(fusor_dir))?;
    let id = new_id()?;
    let suffix = u64::from_be_bytes(random::bytes().map_err(|_| HostIdError::Random)?);
    let tmp = fusor_dir.join(format!("{}.{suffix:016x}.tmp", store::HOST_ID_FILE));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io_at(&tmp))?;

    // Publish the complete file without replacing a concurrent creator's ID.
    let written = writeln!(file, "{id}").and_then(|()| file.sync_all());
    let result = written
        .map_err(io_at(&tmp))
        .and_then(|()| match fs::hard_link(&tmp, &path) {
            Ok(()) => {
                // Make the new name last through a power loss, or the next sign-in
                // would make a different ID. A directory that cannot be synced is
                // not an error: the ID is published and readable now.
                let _ = File::open(fusor_dir).and_then(|dir| dir.sync_all());
                Ok(id)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read(&path),
            Err(error) => Err(io_at(&path)(error)),
        });
    // The outcome is already decided. A temporary that will not go holds only the ID.
    let _ = fs::remove_file(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Barrier;
    use std::thread;

    use super::{HostIdError, load_or_create};
    use crate::chatgpt::store;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_host_id_is_made_once_and_is_a_version_4_urn() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("missing/fusor");
        let path = store::host_id_path(&home);
        let id = load_or_create(&home).unwrap();
        assert_eq!(id.len(), 45);
        assert!(id.starts_with("urn:uuid:"));
        for (i, byte) in id.bytes().enumerate().skip(9) {
            match i {
                17 | 22 | 27 | 32 => assert_eq!(byte, b'-'),
                23 => assert_eq!(byte, b'4'),
                28 => assert!(matches!(byte, b'8' | b'9' | b'a' | b'b')),
                _ => assert!(matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            }
        }
        let written = format!("{id}\n").into_bytes();
        assert_eq!(fs::read(&path).unwrap(), written);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&home), 0o700);
        assert_eq!(load_or_create(&home).unwrap(), id);
        assert_eq!(files(&home), ["host-id"]);
        store::forget(&home).unwrap();
        assert_eq!(fs::read(&path).unwrap(), written);
        assert_eq!(load_or_create(&home).unwrap(), id);
        assert_eq!(files(&home), [store::LOCK_FILE, "host-id"]);

        fs::write(&path, &id).unwrap();
        assert_eq!(load_or_create(&home).unwrap(), id);
        assert_eq!(fs::read(&path).unwrap(), id.as_bytes());
    }

    #[test]
    fn a_malformed_host_id_is_an_error_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = store::host_id_path(home);
        let good = "urn:uuid:01234567-89ab-4cde-8abc-0123456789ab";
        for invalid in [
            "other text".to_owned(),
            String::new(),
            good.strip_prefix("urn:uuid:").unwrap().to_owned(),
            good.to_uppercase(),
            good.replace('a', "A"),
            good.replace('-', ""),
            good.replace("-4cde-", "-1cde-"),
            good.replace("-8abc-", "-cabc-"),
            format!("{good}\nmore text"),
            format!("{good}\n\n"),
            format!("{good}\r\n"),
        ]
        .iter()
        .map(String::as_bytes)
        .chain([b"\xff".as_slice()])
        {
            fs::write(&path, invalid).unwrap();
            let error = load_or_create(home).err().unwrap();
            assert!(matches!(&error, HostIdError::Malformed { path: p } if p == &path));
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.to_string().contains("not a host identifier"));
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        assert_eq!(files(home), ["host-id"]);
    }

    #[test]
    fn creators_that_race_all_get_the_same_host_id() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let start = Barrier::new(8);
        thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        load_or_create(home).unwrap()
                    })
                })
                .collect();
            let ids: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert!(ids.iter().all(|id| id == &ids[0]));
            assert_eq!(
                fs::read_to_string(store::host_id_path(home)).unwrap(),
                format!("{}\n", ids[0])
            );
        });
        assert_eq!(files(home), ["host-id"]);
    }

    #[test]
    fn a_link_at_the_host_id_path_is_never_followed_or_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = store::host_id_path(dir.path());

        // A link to nothing: before, this was a confusing "no such file" for ever.
        std::os::unix::fs::symlink(dir.path().join("gone"), &path).unwrap();
        assert!(matches!(
            load_or_create(dir.path()),
            Err(HostIdError::Malformed { .. })
        ));
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());

        // A link to a file that holds a well-formed ID is still not the host's ID.
        fs::remove_file(&path).unwrap();
        let other = dir.path().join("other");
        fs::write(&other, "urn:uuid:e893bddb-fad7-466d-b296-1dfa7a03299c\n").unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        assert!(matches!(
            load_or_create(dir.path()),
            Err(HostIdError::Malformed { .. })
        ));
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    }
}
