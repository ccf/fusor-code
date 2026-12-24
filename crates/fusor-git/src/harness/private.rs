//! A bare harness for one session in a folder without history. The only shared
//! directory is keyed by the bytes of the canonical path. Each session records
//! the identity of the folder it actually opened, outside the Git object store.

use crate::walk::{Dir, Kind, Stat};
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, openat, renameat, unlinkat};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use fusor_protocol::task::GitSha;
use sha2::{Digest, Sha256};

use super::{GitError, HarnessGit, HarnessRepo, parse_sha};

mod omissions;
pub(super) use omissions::Omissions;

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
        let home = open_chain(fusor_dir, true)?;
        check_owner(&home, 0o022)?;
        let folders = ensure(&home, "folders")?;
        let key = Self::folder_key(root);
        let folder = Arc::new(ensure(&folders, &key)?);
        ensure(&folder, ".home")?;
        let path = fusor_dir.join("folders").join(key);
        let name = format!("{session}.git");
        if matches!(folder.lstat(name.as_bytes()), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            let (mut tmp, repo, _) = init(&path, folder.clone(), false)?;
            create(repo.private_dir()?, IDENTITY)?.write_all(identity)?;
            match renameat(folder.fd(), tmp.name.as_str(), folder.fd(), name.as_str()) {
                Ok(()) => tmp.published = true,
                Err(rustix::io::Errno::NOTEMPTY | rustix::io::Errno::EXIST) => {}
                Err(e) => return Err(io::Error::from(e).into()),
            }
        }
        Self::read_private(&folder, &path, &name, identity)
    }

    fn folder_key(root: &Path) -> String {
        let digest = Sha256::digest(root.as_os_str().as_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn private_path(fusor_dir: &Path, root: &Path, session: &str) -> std::path::PathBuf {
        fusor_dir
            .join("folders")
            .join(Self::folder_key(root))
            .join(format!("{session}.git"))
    }

    /// Read a recorded history without probing the live folder or creating
    /// a new history if the original has gone away.
    pub fn open_saved(
        fusor_dir: &Path,
        root: &Path,
        session: &str,
        branch: &fusor_protocol::journal::BranchState,
        harness_repo: &Path,
    ) -> Result<Self, GitError> {
        Self::check_session(session)?;
        let storage = fusor_dir.canonicalize()?;
        let fusor_protocol::journal::BranchState::Folder { identity, .. } = branch else {
            if !storage.join("repos").symlink_metadata()?.is_dir()
                || !harness_repo.symlink_metadata()?.is_dir()
                || harness_repo.canonicalize()? != harness_repo
            {
                return Err(GitError::Refused("unsafe saved history".into()));
            }
            return Self::open(&storage, harness_repo);
        };
        let expected = Self::private_path(&storage, root, session);
        if expected != harness_repo {
            return Err(GitError::Refused(
                "saved history does not match this folder and session".into(),
            ));
        }
        Self::read_folder(&storage, root, session, identity.as_bytes())
    }

    pub(crate) fn read_folder(
        storage: &Path,
        root: &Path,
        session: &str,
        identity: &[u8],
    ) -> Result<Self, GitError> {
        let home = open_chain(storage, false)?;
        check_owner(&home, 0o022)?;
        let folders = checked_child(&home, "folders")?;
        let key = Self::folder_key(root);
        let folder = checked_child(&folders, &key)?;
        checked_child(&folder, ".home")?;
        let path = storage.join("folders").join(key);
        Self::read_private(&folder, &path, &format!("{session}.git"), identity)
            .map(|(repo, _)| repo)
    }

    fn read_private(
        folder: &Dir,
        path: &Path,
        name: &str,
        identity: &[u8],
    ) -> Result<(Self, GitSha), GitError> {
        let dir = checked_child(folder, name)?;
        check_storage(&dir)?;
        let file = dir.open_file(IDENTITY.as_bytes())?;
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
        let repo = Self::from_git(HarnessGit::pinned(path.join(name), dir))?;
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

    fn private_dir(&self) -> io::Result<&Dir> {
        self.git
            .pinned
            .as_deref()
            .ok_or_else(|| io::Error::other("no pinned private repository"))
    }

    pub(crate) fn private_identity(&self) -> io::Result<(u64, u64)> {
        let stat = self.private_dir()?.stat()?;
        Ok((stat.dev, stat.ino))
    }

    /// Private histories have only loose refs and no automatic maintenance.
    /// Git can resolve the absolute name of a ref lock during commit. Keep
    /// both creation and rename relative to the same verified parent instead.
    pub(super) fn private_ref(
        &self,
        name: &str,
        new: Option<&GitSha>,
        old: Option<&GitSha>,
    ) -> Result<(), GitError> {
        crate::capture::check_capture_ref(name)?;
        let mut parts = name.split('/');
        let leaf = parts
            .next_back()
            .ok_or_else(|| io::Error::other("missing ref name"))?;
        let mut dir = self.private_dir()?.open_dir(b".")?;
        for part in parts {
            dir = ensure(&dir, part)?;
        }
        let lock = format!("{leaf}.lock");
        let mut file = create(&dir, &lock)?;
        let result = (|| {
            if new.is_some() || old.is_some() {
                let current = self.resolve(name)?;
                if current.as_ref() != old {
                    return Err(GitError::Refused(format!("private ref {name} changed")));
                }
            }
            if let Some(new) = new {
                self.git.run_str(&["cat-file", "-e", new.as_str()])?;
                writeln!(file, "{new}")?;
                drop(file);
                renameat(dir.fd(), lock.as_str(), dir.fd(), leaf).map_err(io::Error::from)?;
            } else {
                match unlinkat(dir.fd(), leaf, AtFlags::empty()) {
                    Ok(()) | Err(rustix::io::Errno::NOENT) => (),
                    Err(e) => return Err(io::Error::from(e).into()),
                }
            }
            Ok(())
        })();
        if result.is_err() || new.is_none() {
            let _ = unlinkat(dir.fd(), lock.as_str(), AtFlags::empty());
        }
        result
    }

    /// Only this process writes a session's private refs, and it holds the
    /// session's live lock, so during recovery a leftover lock has no owner.
    pub(super) fn clear_private_lock(&self, name: &str) -> Result<(), GitError> {
        crate::capture::check_capture_ref(name)?;
        let lock = format!("{name}.lock");
        let mut parts = lock.split('/').peekable();
        let mut dir = self.private_dir()?.open_dir(b".")?;
        while let Some(part) = parts.next() {
            let found = match dir.lstat(part.as_bytes()) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                found => found?,
            };
            if parts.peek().is_some() {
                dir = open_checked(&dir, part.as_bytes(), &found)?;
            } else if found.kind == Kind::File {
                unlinkat(dir.fd(), part, AtFlags::empty()).map_err(io::Error::from)?;
            } else {
                return Err(GitError::Refused(format!("unexpected lock for {name}")));
            }
        }
        Ok(())
    }

    /// An unlinked spool cannot be redirected by renaming a storage parent.
    pub(crate) fn spool(&self) -> io::Result<File> {
        let dir = self.private_dir()?;
        let name = format!(".spool-{:032x}", fastrand::u128(..));
        let file = create(dir, &name)?;
        unlinkat(dir.fd(), name.as_str(), AtFlags::empty())?;
        Ok(file)
    }

    /// Keep Git's attribute data separate from the session's objects and refs.
    pub(crate) fn rules_scratch(
        &self,
        ignorecase: bool,
    ) -> Result<(Scratch, Self, GitSha), GitError> {
        let path = self
            .path()
            .parent()
            .ok_or_else(|| io::Error::other("missing private storage directory"))?;
        let folder = open_chain(path, false)?;
        check_owner(&folder, 0o077)?;
        checked_child(&folder, ".home")?;
        init(path, Arc::new(folder), ignorecase)
    }

    pub(crate) fn write_attributes(&self, info: bool, bytes: &[u8]) -> io::Result<()> {
        let dir = self.private_dir()?;
        let sub;
        let target = if info {
            sub = ensure(dir, "info")?;
            &sub
        } else {
            dir
        };
        create(target, "attributes")?.write_all(bytes)
    }

    /// Validate the name once more before publication. Git continues using the
    /// held descriptor, never the checked pathname.
    pub(crate) fn check_private_storage(&self) -> Result<(), GitError> {
        let dir = self.private_dir()?;
        let current = open_chain(self.path(), false)?;
        if !current.stat()?.same_file(&dir.stat()?) {
            return Err(GitError::Refused(
                "private repository changed during capture".into(),
            ));
        }
        check_storage(dir)
    }

    pub(crate) fn prepare_storage(path: &Path) -> io::Result<()> {
        check_owner(&open_chain(path, true)?, 0o022)
    }

    /// Pin an existing private session directory for landing recovery.
    pub(crate) fn session_dir(storage: &Path, session: &str) -> io::Result<Dir> {
        Self::check_session(session).map_err(io::Error::other)?;
        let home = open_chain(storage, false)?;
        checked_child(&checked_child(&home, "sessions")?, session)
    }
}

fn create(dir: &Dir, name: &str) -> io::Result<File> {
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(File::from(openat(
        dir.fd(),
        name,
        flags,
        Mode::from_raw_mode(0o600),
    )?))
}

// Each component is a single name under an open parent. A link planted
// anywhere in the canonical path must fail before any write below it.
fn open_chain(path: &Path, make: bool) -> io::Result<Dir> {
    let mut dir = Dir::open_root(Path::new("/"))?;
    let relative = path.strip_prefix("/").map_err(io::Error::other)?;
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(io::Error::other("non-canonical private storage directory"));
        };
        let checked = match dir.lstat(name.as_bytes()) {
            Err(e) if make && e.kind() == io::ErrorKind::NotFound => {
                mkdirat(dir.fd(), name, Mode::from_raw_mode(0o700)).or_else(|e| {
                    if e == rustix::io::Errno::EXIST {
                        Ok(())
                    } else {
                        Err(e)
                    }
                })?;
                dir.lstat(name.as_bytes())?
            }
            result => result?,
        };
        dir = open_checked(&dir, name.as_bytes(), &checked)?;
    }
    Ok(dir)
}

fn open_checked(parent: &Dir, name: &[u8], checked: &Stat) -> io::Result<Dir> {
    let opened = parent.open_dir(name)?;
    if !checked.same_file(&opened.stat()?) {
        return Err(io::Error::other("private directory changed while opening"));
    }
    Ok(opened)
}

fn check_owner(dir: &Dir, forbidden: rustix::fs::RawMode) -> io::Result<()> {
    let st = rustix::fs::fstat(dir.fd())?;
    if st.st_uid != rustix::process::geteuid().as_raw() || st.st_mode & forbidden != 0 {
        return Err(io::Error::other(
            "unsafe private storage owner or permissions",
        ));
    }
    Ok(())
}

fn checked_child(parent: &Dir, name: &str) -> io::Result<Dir> {
    let st = parent.lstat(name.as_bytes())?;
    let dir = open_checked(parent, name.as_bytes(), &st)?;
    check_owner(&dir, 0o077)?;
    Ok(dir)
}

fn ensure(parent: &Dir, name: &str) -> io::Result<Dir> {
    match mkdirat(parent.fd(), name, Mode::from_raw_mode(0o700)) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => checked_child(parent, name),
        Err(e) => Err(e.into()),
    }
}

fn inspect_storage(
    dir: &Dir,
    depth: usize,
    lstat: &mut impl FnMut(&Dir, &[u8]) -> io::Result<Stat>,
) -> Result<(), GitError> {
    if depth > 128 {
        return Err(GitError::Refused(
            "private history is too deeply nested".into(),
        ));
    }
    // Checkout cleanup can unlink a ref and then its lock after we list them.
    // Recheck this directory from the start only for a vanished listed name.
    let mut retries = 2;
    'list: loop {
        for name in dir.names(usize::MAX)? {
            let st = match lstat(dir, &name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && retries > 0 => {
                    retries -= 1;
                    continue 'list;
                }
                result => result?,
            };
            match st.kind {
                Kind::Dir => inspect_storage(&open_checked(dir, &name, &st)?, depth + 1, lstat)?,
                Kind::File if st.nlink == 1 => (),
                _ => {
                    return Err(GitError::Refused(
                        "unexpected link or special file in private history".into(),
                    ));
                }
            }
        }
        return Ok(());
    }
}

/// Git writes pack files and ref locks in existing directories. Inspect the
/// pinned tree without following links, including during the second check.
fn check_storage(dir: &Dir) -> Result<(), GitError> {
    check_owner(dir, 0o077)?;
    inspect_storage(dir, 0, &mut Dir::lstat)?;
    for name in [b"commondir".as_slice(), b"objects/info/alternates"] {
        match dir.lstat(name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => {
                return Err(GitError::Refused(
                    "private history is no longer self-contained".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Temporary directories are also cleaned up relative to their original
/// parent. Never remove a replacement if their names have been swapped.
pub(crate) struct Scratch {
    parent: Arc<Dir>,
    name: String,
    stat: Stat,
    published: bool,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.published
            && self
                .parent
                .lstat(self.name.as_bytes())
                .is_ok_and(|st| st.same_file(&self.stat))
        {
            let _ = crate::task_fs::remove_scratch(self.parent.fd(), &self.name);
        }
    }
}

fn init(
    path: &Path,
    parent: Arc<Dir>,
    ignorecase: bool,
) -> Result<(Scratch, HarnessRepo, GitSha), GitError> {
    let name = format!(".tmp-{:032x}", fastrand::u128(..));
    mkdirat(parent.fd(), name.as_str(), Mode::from_raw_mode(0o700)).map_err(io::Error::from)?;
    let stat = parent.lstat(name.as_bytes())?;
    let tmp = Scratch {
        parent,
        name,
        stat,
        published: false,
    };
    let opened = open_checked(&tmp.parent, tmp.name.as_bytes(), &tmp.stat)?;
    check_owner(&opened, 0o077)?;
    // Even with --git-dir=., git init and git config can turn their lock
    // paths back into absolute names. Make the documented bare layout
    // (gitrepository-layout) through the held directory instead.
    let objects = ensure(&opened, "objects")?;
    ensure(&objects, "pack")?;
    ensure(&objects, "info")?;
    let refs = ensure(&opened, "refs")?;
    ensure(&refs, "heads")?;
    ensure(&refs, "tags")?;
    create(&opened, "HEAD")?.write_all(b"ref: refs/heads/main\n")?;
    writeln!(
        create(&opened, "config")?,
        "[core]\nrepositoryformatversion = 0\nbare = true\nsharedRepository = 0600\nignorecase = {ignorecase}\n[gc]\nauto = 0\n[maintenance]\nauto = false"
    )?;
    let git = HarnessGit::pinned(path.join(&tmp.name), opened);
    let repo = HarnessRepo::from_git(git)?;
    let empty = parse_sha(&repo.git.run(&[OsStr::new("mktree")], None)?, "mktree")?;
    let base = repo.commit_tree(&empty, &[], "fusor: empty folder base\n")?;
    repo.update_ref(BASE, &base, None)?;
    Ok((tmp, repo, base))
}

#[cfg(test)]
mod tests {
    use super::{Dir, GitError, HarnessRepo, IDENTITY, inspect_storage};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::Path;
    use std::{fs, io};

    #[test]
    fn inspection_survives_a_checkout_unpinned_after_listing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let (repo, base) = HarnessRepo::private(&home, Path::new("/project"), "s", b"id").unwrap();
        let pin = "refs/fusor/base/s/t1";
        repo.pin(pin, &base).unwrap();
        let mut unpinned = false;
        inspect_storage(repo.private_dir().unwrap(), 0, &mut |dir, name| {
            if name == b"t1" {
                repo.unpin_checkout(pin).unwrap();
                unpinned = true;
            }
            dir.lstat(name)
        })
        .unwrap();
        assert!(unpinned);
    }

    #[test]
    fn inspection_checks_new_names_in_the_same_directory_after_a_lock_disappears() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(tmp.path()).unwrap();
        let refs = tmp.path().join("refs");
        fs::create_dir(&refs).unwrap();
        fs::write(refs.join("t1.lock"), "").unwrap();
        let mut visits = 0;
        let result = inspect_storage(&dir, 0, &mut |dir, name| {
            if name == b"refs" {
                visits += 1;
            } else if name == b"t1.lock" {
                fs::remove_file(refs.join("t1.lock")).unwrap();
                symlink("missing", refs.join("t1")).unwrap();
            }
            dir.lstat(name)
        });
        assert!(matches!(result, Err(GitError::Refused(msg)) if msg.contains("unexpected link")));
        assert_eq!(visits, 1);
    }

    #[test]
    fn inspection_retries_only_missing_children_and_stops_under_churn() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(tmp.path()).unwrap();
        fs::write(tmp.path().join("t1"), "").unwrap();
        for (errno, attempts) in [(libc::EACCES, 1), (libc::EIO, 1), (libc::ENOENT, 3)] {
            let mut calls = 0;
            let result = inspect_storage(&dir, 0, &mut |_, _| {
                calls += 1;
                assert!(calls <= attempts);
                Err(io::Error::from_raw_os_error(errno))
            });
            assert!(matches!(result, Err(GitError::Io(e)) if e.raw_os_error() == Some(errno)));
            assert_eq!(calls, attempts);
        }
    }

    #[test]
    fn inspection_fails_if_a_checked_directory_disappears_before_open() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = Dir::open_root(tmp.path()).unwrap();
        let refs = tmp.path().join("refs");
        fs::create_dir(&refs).unwrap();
        let result = inspect_storage(&dir, 0, &mut |dir, name| {
            let st = dir.lstat(name)?;
            fs::remove_dir(&refs).unwrap();
            Ok(st)
        });
        assert!(matches!(result, Err(GitError::Io(e)) if e.kind() == io::ErrorKind::NotFound));
    }

    #[test]
    fn private_history_requires_its_identity_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let open = || HarnessRepo::private(&home, Path::new("/project"), "s", b"id");
        let (repo, _) = open().unwrap();
        fs::remove_file(repo.path().join(IDENTITY)).unwrap();
        assert!(matches!(open(), Err(GitError::Io(e)) if e.kind() == io::ErrorKind::NotFound));
    }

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
        let (guard, scratch, empty) = repo.rules_scratch(false).unwrap();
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
