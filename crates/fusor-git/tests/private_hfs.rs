//! Exercise the scan cache with real one-second file timestamps on HFS+.
#![cfg(target_os = "macos")]

mod common;

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use common::Fixture;
use fusor_config::{ConfigPaths, StdFs, TrustState};
use fusor_git::snapshot::SnapshotSource;
use fusor_git::{Caps, UserEnv};
use fusor_secrets::Scanner;

fn hdiutil(args: &[&str], paths: &[&Path]) -> io::Result<()> {
    let out = Command::new("/usr/bin/hdiutil")
        .args(args)
        .args(paths)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "hdiutil {} failed ({}): {}",
            args[0],
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

struct Image {
    scratch: tempfile::TempDir,
    mount: PathBuf,
    device: u64,
}

impl Image {
    fn attach() -> io::Result<Self> {
        let mut scratch = tempfile::tempdir()?;
        let dir = scratch.path().canonicalize()?;
        let image = dir.join("test.dmg");
        let mount = dir.join("volume");
        fs::create_dir(&mount)?;
        let original = mount.metadata()?.dev();
        hdiutil(
            &[
                "create",
                "-size",
                "16m",
                "-layout",
                "NONE",
                "-fs",
                "HFS+",
                "-nospotlight",
            ],
            &[&image],
        )?;
        let attached = hdiutil(
            &[
                "attach",
                "-nobrowse",
                "-noautoopen",
                "-mount",
                "required",
                "-mountpoint",
            ],
            &[&mount, &image],
        );
        // Guard even a partial attachment before propagating command errors.
        let device = match mount.symlink_metadata() {
            Ok(m) if m.is_dir() && m.dev() != original => m.dev(),
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                scratch.disable_cleanup(true);
                return Err(io::Error::new(
                    e.kind(),
                    format!("cannot verify {}: {e}", mount.display()),
                ));
            }
            _ => {
                attached?;
                return Err(io::Error::other("HFS+ did not mount at the requested path"));
            }
        };
        let guard = Self {
            scratch,
            mount,
            device,
        };
        attached?;
        Ok(guard)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // Never detach by a guessed /dev name or recursively delete a live mount.
        for _ in 0..3 {
            if !self
                .mount
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && m.dev() == self.device)
            {
                break;
            }
            match hdiutil(&["detach"], &[&self.mount]) {
                Ok(()) => return,
                Err(e) => {
                    eprintln!("{e}");
                    sleep(Duration::from_millis(200));
                }
            }
        }
        self.scratch.disable_cleanup(true);
        eprintln!(
            "could not safely detach the test image at {}",
            self.mount.display()
        );
    }
}

#[test]
fn same_second_rewrite_on_hfs_plus_changes_the_snapshot() {
    let image = match Image::attach() {
        Ok(image) => image,
        Err(e) => {
            eprintln!("skipping HFS+ snapshot test: {e}");
            return;
        }
    };
    let fx = Fixture::new();
    let root = image.mount.join("project");
    fs::create_dir(&root).unwrap();
    let env = BTreeMap::from([
        ("HOME".into(), fx.home.display().to_string()),
        ("FUSOR_HOME".into(), fx.fusor.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, &root, &StdFs::new(&env));
    let mut source = SnapshotSource::new_with_env(
        &paths,
        TrustState::Trusted,
        "hfs",
        &Scanner::empty(),
        UserEnv::isolated(&fx.home),
    )
    .unwrap();
    // Initialise storage outside the timed interval.
    source.take(Caps::default(), |_| true).unwrap();
    let file = root.join("note");
    for _ in 0..4 {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_millis();
        sleep(Duration::from_millis(1010 - u64::from(elapsed)));
        fs::write(&file, "before").unwrap();
        let old = file.metadata().unwrap();
        let a = source.take(Caps::default(), |_| true).unwrap();
        fs::write(&file, "after!").unwrap();
        let new = file.metadata().unwrap();
        assert_eq!((old.ino(), old.len()), (new.ino(), new.len()));
        if (old.ctime(), old.mtime()) != (new.ctime(), new.mtime()) {
            continue;
        }
        assert_eq!((old.ctime_nsec(), old.mtime_nsec()), (0, 0));
        assert_eq!((new.ctime_nsec(), new.mtime_nsec()), (0, 0));
        let b = source.take(Caps::default(), |_| true).unwrap();
        let repo = source.repo().unwrap();
        let note = Path::new("note");
        for (tree, expected) in [(&a.tree, b"before"), (&b.tree, b"after!")] {
            let entries = repo.ls_tree_paths(tree, &[note]).unwrap();
            assert_eq!(repo.read_blob(&entries[0].sha).unwrap(), expected);
        }
        assert_eq!(source.changes(&a, &b).unwrap().changes[0].path, note);
        return;
    }
    eprintln!("skipping HFS+ snapshot test: all four captures crossed a one-second boundary");
}
