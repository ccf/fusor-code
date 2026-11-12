//! The git version check, against a fake git on `PATH` in a child process.

mod common;

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{Fixture, is_child, rerun_in_child};
use fusor_git::{GitError, HarnessRepo};

/// A directory holding a `git` that reports `version` for `--version` and runs the real git
/// for everything else.
fn fake_git_path(fx: &Fixture, version: &str) -> OsString {
    let real = String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let bin = fx.root.join("fakebin");
    fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --version ] && {{ echo 'git version {version}'; exit 0; }}; done\nexec {} \"$@\"\n",
        real.trim()
    );
    fs::write(bin.join("git"), script).unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    path
}

#[test]
fn old_git_is_refused_when_the_harness_repo_opens() {
    if is_child() {
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        let user = fx.discover(&repo);
        match HarnessRepo::open_or_create(&fx.fusor, &user) {
            Err(GitError::Refused(msg)) => {
                assert!(msg.contains("2.34.1"), "{msg}");
                assert!(msg.contains("2.40"), "{msg}");
                assert!(msg.contains("git-scm.com"), "{msg}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(
            !fx.fusor
                .join(format!("repos/{}.git", user.repo_hash()))
                .exists()
        );
        return;
    }
    let fx = Fixture::new();
    rerun_in_child(
        "old_git_is_refused_when_the_harness_repo_opens",
        &[("PATH", fake_git_path(&fx, "2.34.1"))],
    );
}

#[test]
fn new_enough_git_is_accepted() {
    if is_child() {
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        HarnessRepo::open_or_create(&fx.fusor, &fx.discover(&repo)).unwrap();
        return;
    }
    let fx = Fixture::new();
    rerun_in_child(
        "new_enough_git_is_accepted",
        &[("PATH", fake_git_path(&fx, "2.40.0.windows.1"))],
    );
}
