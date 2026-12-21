//! A bare harness for one session in a folder without history. The only shared
//! directory is keyed by the bytes of the canonical path. Each session records
//! the identity of the folder it actually opened, outside the Git object store.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use fusor_protocol::task::GitSha;
use sha2::{Digest, Sha256};

use super::{GitError, HarnessGit, HarnessRepo, parse_sha};

const BASE: &str = "refs/fusor/empty";
const IDENTITY: &str = "fusor-identity";

impl HarnessRepo {
    /// A session is a single component in both a path and a Git ref.
    pub(crate) fn check_session(session: &str) -> Result<(), GitError> {
        if session.is_empty()
            || !session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(GitError::Refused("invalid snapshot session id".into()));
        }
        Ok(())
    }

    /// Called with canonical paths after checking for storage overlap. Publish a
    /// whole directory in one rename. A competing creator must pass the same
    /// identity check as an existing history.
    pub(crate) fn private(
        fusor_dir: &Path,
        root: &Path,
        session: &str,
        identity: &[u8],
    ) -> Result<(Self, GitSha), GitError> {
        Self::check_session(session)?;
        check_dir(fusor_dir, 0o022)?;
        let folders = fusor_dir.join("folders");
        create_private(&folders)?;
        let digest = Sha256::digest(root.as_os_str().as_bytes());
        let key: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let folder = folders.join(key);
        create_private(&folder)?;
        create_private(&folder.join(".home"))?;
        let path = folder.join(format!("{session}.git"));
        if matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            let (tmp, _, _) = init(&folder)?;
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(tmp.path().join(IDENTITY))?
                .write_all(identity)?;
            match fs::rename(tmp.path(), &path) {
                Ok(()) => drop(tmp.keep()),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::AlreadyExists
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        check_storage(&path)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.join(IDENTITY))?;
        let stat = file.metadata()?;
        let mut saved = Vec::new();
        if stat.is_file() && stat.nlink() == 1 && stat.mode() & 0o077 == 0 {
            file.take(identity.len() as u64 + 1)
                .read_to_end(&mut saved)?;
        }
        if saved != identity || identity.is_empty() {
            return Err(GitError::Refused(
                "the folder identity changed since private history was created".into(),
            ));
        }
        let repo = Self::from_git(HarnessGit::in_directory(&folder, &path)?)?;
        let base = repo
            .resolve(BASE)?
            .ok_or_else(|| GitError::Refused("private history has no empty base".into()))?;
        if repo.git.run_str(&["rev-parse", "--is-bare-repository"])? != "true"
            || !repo.ls_tree(&base)?.is_empty()
            || repo.git.run_str(&["rev-list", "--parents", "-1", BASE])? != base.as_str()
        {
            return Err(GitError::Refused(
                "invalid private history or empty base".into(),
            ));
        }
        Ok((repo, base))
    }

    /// Keep Git's attribute data separate from the session's objects and refs.
    /// Dropping the temporary directory discards the entire rules repository.
    pub(crate) fn rules_scratch(&self) -> Result<(tempfile::TempDir, Self, GitSha), GitError> {
        let folder = self
            .path()
            .parent()
            .ok_or_else(|| GitError::Refused("missing private storage directory".into()))?;
        check_dir(folder, 0o077)?;
        check_dir(&folder.join(".home"), 0o077)?;
        init(folder)
    }

    /// Recheck after the walk, before Git opens any object or ref for writing.
    pub(crate) fn check_private_storage(&self) -> Result<(), GitError> {
        check_storage(self.path())
    }
}

fn check_dir(path: &Path, forbidden: u32) -> Result<(), GitError> {
    let stat = path.symlink_metadata()?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if !stat.is_dir()
        || stat.uid() != unsafe { libc::geteuid() }
        || stat.mode() & forbidden != 0
        || path.canonicalize()? != path
    {
        return Err(GitError::Refused(format!(
            "unsafe private history directory {}",
            path.display()
        )));
    }
    Ok(())
}

fn create_private(path: &Path) -> Result<(), GitError> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    check_dir(path, 0o077)
}

/// Git will create pack files and ref locks inside existing directories. A link
/// anywhere in this repository could redirect its writes into the project. This
/// storage is never a linked worktree and never borrows another repo's objects.
fn check_storage(path: &Path) -> Result<(), GitError> {
    check_dir(path, 0o077)?;
    let mut pending = vec![path.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if !kind.is_file() {
                return Err(GitError::Refused(
                    "unexpected link or special file in private history".into(),
                ));
            }
        }
    }
    if path.join("commondir").try_exists()? || path.join("objects/info/alternates").try_exists()? {
        return Err(GitError::Refused(
            "private history is no longer self-contained".into(),
        ));
    }
    Ok(())
}

fn init(folder: &Path) -> Result<(tempfile::TempDir, HarnessRepo, GitSha), GitError> {
    let tmp = tempfile::Builder::new()
        .prefix(".tmp-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(folder)?;
    let git = HarnessGit::in_directory(folder, tmp.path())?;
    // Empty template disables even system templates. Explicit octal sharing
    // keeps files 0600 and directories 0700, including subsequent pack writes.
    git.run_str(&["init", "--bare", "--quiet", "--template=", "--shared=0600"])?;
    git.run_str(&["config", "gc.auto", "0"])?;
    git.run_str(&["config", "maintenance.auto", "false"])?;
    let repo = HarnessRepo::from_git(git)?;
    let empty = parse_sha(&repo.git.run(&[OsStr::new("mktree")], None)?, "mktree")?;
    let base = repo.commit_tree(&empty, &[], "fusor: empty folder base\n")?;
    repo.update_ref(BASE, &base, None)?;
    Ok((tmp, repo, base))
}

#[cfg(test)]
mod tests {
    use super::super::HarnessRepo;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::Path;

    fn check_permissions(root: &Path) {
        let metadata = root.symlink_metadata().unwrap();
        assert_eq!(metadata.mode() & 0o077, 0, "{}", root.display());
        if metadata.is_dir() {
            for name in fs::read_dir(root).unwrap() {
                check_permissions(&name.unwrap().path());
            }
        }
    }

    #[test]
    fn private_base_is_empty_and_bound_to_one_folder_and_session() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let root = Path::new("/project");
        let open = || HarnessRepo::private(&home, root, "s1", b"dev-inode").unwrap();
        let (repo, base) = open();
        assert!(repo.ls_tree(&base).unwrap().is_empty());
        assert!(
            repo.resolve(&format!("{}^", base.as_str()))
                .unwrap()
                .is_none()
        );
        assert_eq!(repo.path().file_name().unwrap(), "s1.git");
        assert_eq!(
            repo.path().parent().unwrap().parent().unwrap(),
            home.join("folders")
        );
        assert_eq!(
            repo.git()
                .run_str(&["rev-parse", "--is-bare-repository"])
                .unwrap(),
            "true"
        );
        assert_eq!(repo.git().run_str(&["config", "gc.auto"]).unwrap(), "0");
        let (same, again) = open();
        assert_eq!(same.path(), repo.path());
        assert_eq!(again, base);
        assert!(HarnessRepo::private(&home, root, "s1", b"replaced").is_err());
        let (other, _) = HarnessRepo::private(&home, root, "s2", b"dev-inode").unwrap();
        assert_ne!(other.path(), repo.path());
        let (other, _) =
            HarnessRepo::private(&home, Path::new("/elsewhere"), "s1", b"dev-inode").unwrap();
        assert_ne!(other.path(), repo.path());
        check_permissions(&home.join("folders"));
        let (guard, scratch, empty) = repo.rules_scratch().unwrap();
        assert_ne!(scratch.path(), repo.path());
        assert!(scratch.ls_tree(&empty).unwrap().is_empty());
        drop(guard);
        assert!(!scratch.path().exists());
        repo.unpin("refs/fusor/empty").unwrap();
        assert!(HarnessRepo::private(&home, root, "s1", b"dev-inode").is_err());
    }

    #[test]
    fn imported_blobs_packs_and_refs_stay_private() {
        use std::fmt::Write;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let (repo, _) = HarnessRepo::private(&home, Path::new("/project"), "s", b"device").unwrap();
        // Small imports unpack loose objects, larger ones leave the pack in place.
        for count in [1, 300] {
            let mut stream = format!(
                "commit refs/fusor/test/{count}\ncommitter Fusor <fusor@localhost> 0 +0000\ndata 0\n\ndeleteall\n"
            );
            for i in 0..count {
                writeln!(stream, "M 100644 inline f{i}\ndata 3\n{i:03}").unwrap();
            }
            stream.push('\n');
            repo.fast_import(stream.as_bytes()).unwrap();
            check_permissions(&home.join("folders"));
        }
    }

    #[test]
    fn refuses_session_paths_and_links_into_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        let open = |id| HarnessRepo::private(&home, &root, id, b"identity");
        for invalid in ["", "..", "/project", "../project", "a/b", "a\nb"] {
            assert!(open(invalid).is_err());
        }
        let folders = home.join("folders");
        symlink(&root, &folders).unwrap();
        assert!(open("s1").is_err());
        fs::remove_file(&folders).unwrap();
        let (repo, _) = open("s1").unwrap();
        let pack = repo.path().join("objects/pack");
        fs::remove_dir(&pack).unwrap();
        symlink(&root, &pack).unwrap();
        assert!(open("s1").is_err());
        fs::remove_file(&pack).unwrap();
        fs::create_dir(&pack).unwrap();
        fs::set_permissions(&pack, fs::Permissions::from_mode(0o700)).unwrap();
        let sibling = repo.path().with_file_name("s2.git");
        symlink(&root, &sibling).unwrap();
        assert!(open("s2").is_err());
        let empty = repo.git().empty_home();
        fs::remove_dir(empty).unwrap();
        symlink(&root, empty).unwrap();
        assert!(open("s1").is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        fs::set_permissions(folders, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(open("s3").is_err());
    }
}
