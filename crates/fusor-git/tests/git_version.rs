//! The git version check, against a fake git on `PATH` in a child process.

mod common;

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{Fixture, is_child, rerun_in_child};
use fusor_git::{GitError, HarnessRepo, UserEnv, UserRepo};

/// A directory holding a `git` that reports `version` for `--version` and runs the real git
/// for everything else.
fn fake_git_path(fx: &Fixture, version: &str) -> OsString {
    fake_git_path_failing_while(fx, version, &fx.root.join("never-exists"))
}

/// As [`fake_git_path`], but `git --version` fails while `flag` exists.
fn fake_git_path_failing_while(fx: &Fixture, version: &str, flag: &std::path::Path) -> OsString {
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
        "#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = --version ] && {{ [ -e '{}' ] && exit 127; echo 'git version {version}'; exit 0; }}; done\nexec {} \"$@\"\n",
        flag.display(),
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

#[test]
fn old_git_is_refused_at_discovery() {
    if is_child() {
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        match UserRepo::discover_with(&repo, UserEnv::isolated(&fx.home)) {
            Err(GitError::Refused(msg)) => {
                assert!(msg.contains("2.30.2") && msg.contains("2.40"), "{msg}");
                assert!(msg.contains("git-scm.com"), "{msg}");
            }
            other => panic!("expected a version refusal, got {other:?}"),
        }
        return;
    }
    let fx = Fixture::new();
    rerun_in_child(
        "old_git_is_refused_at_discovery",
        &[("PATH", fake_git_path(&fx, "2.30.2"))],
    );
}

#[test]
fn a_failed_version_probe_is_not_kept() {
    if is_child() {
        let flag = std::path::PathBuf::from(std::env::var_os("FUSOR_GIT_TEST_FLAG").unwrap());
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        fs::write(&flag, "").unwrap();
        assert!(UserRepo::discover_with(&repo, UserEnv::isolated(&fx.home)).is_err());
        fs::remove_file(&flag).unwrap();
        UserRepo::discover_with(&repo, UserEnv::isolated(&fx.home)).unwrap();
        return;
    }
    let fx = Fixture::new();
    let flag = fx.root.join("version-fails");
    rerun_in_child(
        "a_failed_version_probe_is_not_kept",
        &[
            ("PATH", fake_git_path_failing_while(&fx, "2.54.0", &flag)),
            ("FUSOR_GIT_TEST_FLAG", flag.into()),
        ],
    );
}
