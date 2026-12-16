//! `~/.fusor/credentials.json`: the provider keys `fusor setup` stores, by provider name
//! (`{"anthropic": "...", "openai": "...", "openrouter": "..."}`). Fusor writes it with mode
//! 0600 and refuses to read it when group or others can (Ruling P8). Keys in the environment
//! come first; this file fills in the rest.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fusor_protocol::ProviderId;
use serde_json::{Map, Value};

/// The file's name in the Fusor home.
pub(crate) const FILE: &str = "credentials.json";

/// The credentials file in `fusor_dir`.
pub(crate) fn path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(FILE)
}

/// Keys by provider. It has no `Debug`, so a key is never printed by accident.
#[derive(Default, Clone)]
pub(crate) struct Keys(pub(crate) BTreeMap<ProviderId, String>);

/// The credentials file cannot be used.
#[derive(Debug)]
pub(crate) enum CredentialsError {
    /// Group or others can read or write it.
    Exposed {
        path: PathBuf,
        mode: u32,
    },
    Io {
        path: PathBuf,
        error: io::Error,
    },
    /// It is not a JSON object of strings.
    Invalid {
        path: PathBuf,
    },
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exposed { path, mode } => write!(
                f,
                "{p} has mode {mode:03o}, so group or others can read it, and Fusor will not \
                 use its keys; run `chmod 600 {p}`",
                p = path.display()
            ),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Invalid { path } => write!(
                f,
                "{} is not a JSON object of provider keys; fix it or run `fusor setup`",
                path.display()
            ),
        }
    }
}

/// The keys in `fusor_dir`'s credentials file; none when it does not exist.
pub(crate) fn load(fusor_dir: &Path) -> Result<Keys, CredentialsError> {
    let path = path(fusor_dir);
    let io = |error| CredentialsError::Io {
        path: path.clone(),
        error,
    };
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Keys::default()),
        Err(e) => return Err(io(e)),
    };
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(CredentialsError::Exposed { path, mode });
    }
    let text = fs::read_to_string(&path).map_err(io)?;
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return Err(CredentialsError::Invalid { path });
    };
    let mut keys = BTreeMap::new();
    for (name, v) in map {
        let Some(provider) = ProviderId::ALL.into_iter().find(|p| p.as_str() == name) else {
            continue;
        };
        match v {
            Value::String(k) if !k.is_empty() => {
                keys.insert(provider, k);
            }
            Value::String(_) => {}
            _ => return Err(CredentialsError::Invalid { path }),
        }
    }
    Ok(Keys(keys))
}

/// Adds `keys` to `fusor_dir`'s credentials file, keeping the keys already there for other
/// providers. The file is written whole ([`write_whole`]) with mode 0600, so it is never
/// readable by others, even for a moment.
pub(crate) fn store(fusor_dir: &Path, keys: &Keys) -> Result<(), CredentialsError> {
    let mut all = load(fusor_dir)?;
    all.0.extend(keys.0.iter().map(|(p, k)| (*p, k.clone())));
    write_keys(fusor_dir, &all)
}

/// The name beside the credentials file that [`replace`] keeps a broken file's copy under.
pub(crate) fn bad_path(fusor_dir: &Path) -> PathBuf {
    fusor_dir.join(format!("{FILE}.bad"))
}

/// Replaces a credentials file that cannot be read as keys with `keys` alone, first keeping
/// a copy of it at [`bad_path`] with mode 0600.
pub(crate) fn replace(fusor_dir: &Path, keys: &Keys) -> Result<(), CredentialsError> {
    let path = path(fusor_dir);
    let bad = bad_path(fusor_dir);
    let kept = match fs::read(&path) {
        Ok(old) => write_whole(&bad, &old, 0o600),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    kept.map_err(|error| CredentialsError::Io { path: bad, error })?;
    write_keys(fusor_dir, keys)
}

fn write_keys(fusor_dir: &Path, keys: &Keys) -> Result<(), CredentialsError> {
    let path = path(fusor_dir);
    let map: Map<String, Value> = keys
        .0
        .iter()
        .map(|(p, k)| (p.as_str().to_owned(), Value::String(k.clone())))
        .collect();
    let text = serde_json::to_string_pretty(&Value::Object(map)).expect("a map serializes");
    write_whole(&path, format!("{text}\n").as_bytes(), 0o600)
        .map_err(|error| CredentialsError::Io { path, error })
}

/// Writes `bytes` to `path` whole: to a temporary file beside it, created with `mode` and
/// synced, then renamed over `path`. A full disk or an interruption leaves the old file as
/// it was.
pub(crate) fn write_whole(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}", std::process::id()));
    write_whole_via(path, &tmp, bytes, mode)
}

/// Like `write_whole`, with a temporary name reserved by the caller.
pub(crate) fn write_whole_via(path: &Path, tmp: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let write = || -> io::Result<()> {
        let _ = fs::remove_file(tmp);
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(tmp, path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_temporary_is_replaced_and_gone_after_the_write() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("record");
        let tmp = dir.path().join("record.tmp");
        fs::write(&tmp, b"stale").unwrap();

        write_whole_via(&target, &tmp, b"new", 0o600).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new");
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!tmp.exists());
    }

    #[test]
    fn a_failed_named_write_leaves_the_old_file_and_no_temporary() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("record");
        let tmp = dir.path().join("record.tmp");
        fs::create_dir(&target).unwrap();

        assert!(write_whole_via(&target, &tmp, b"new", 0o600).is_err());
        assert!(target.is_dir());
        assert!(!tmp.exists());
    }

    #[test]
    fn store_then_load_round_trips_and_keeps_other_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let one = Keys(BTreeMap::from([(
            ProviderId::Anthropic,
            "a-key".to_owned(),
        )]));
        store(dir.path(), &one).unwrap();
        let two = Keys(BTreeMap::from([(ProviderId::OpenAi, "o-key".to_owned())]));
        store(dir.path(), &two).unwrap();
        let got = load(dir.path()).unwrap().0;
        assert_eq!(
            got.get(&ProviderId::Anthropic).map(String::as_str),
            Some("a-key")
        );
        assert_eq!(
            got.get(&ProviderId::OpenAi).map(String::as_str),
            Some("o-key")
        );
        let mode = fs::metadata(path(dir.path())).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn replace_keeps_a_copy_of_a_broken_file() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::write(path(dir.path()), "not json").unwrap();
        fs::set_permissions(path(dir.path()), fs::Permissions::from_mode(0o600)).unwrap();
        let one = Keys(BTreeMap::from([(
            ProviderId::Anthropic,
            "a-key".to_owned(),
        )]));
        assert!(matches!(
            store(dir.path(), &one),
            Err(CredentialsError::Invalid { .. })
        ));
        replace(dir.path(), &one).unwrap();
        let got = load(dir.path()).unwrap().0;
        assert_eq!(
            got.get(&ProviderId::Anthropic).map(String::as_str),
            Some("a-key")
        );
        let bad = bad_path(dir.path());
        assert_eq!(fs::read_to_string(&bad).unwrap(), "not json");
        let mode = fs::metadata(&bad).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_file_others_can_read_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::write(path(dir.path()), r#"{"anthropic": "a-key"}"#).unwrap();
        fs::set_permissions(path(dir.path()), fs::Permissions::from_mode(0o644)).unwrap();
        let e = load(dir.path()).err().unwrap().to_string();
        assert!(e.contains("chmod 600"), "{e}");
        assert!(!e.contains("a-key"), "{e}");
    }
}
