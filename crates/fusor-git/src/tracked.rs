//! Whether the local settings file belongs to the repository.

use std::path::Path;
use std::process::{Command, Stdio};

/// Ask only after trust. Outside a repository the file is local. In a repository
/// only git's explicit "unmatched" answer can exempt it from the rules check.
pub fn tracks(root: &Path, file: &Path) -> bool {
    query(root, file, &mut crate::runner::base_command(root))
}

fn query(root: &Path, file: &Path, git: &mut Command) -> bool {
    if matches!(root.join(".git").try_exists(), Ok(false)) {
        return false;
    }
    !matches!(
        git.args(["ls-files", "--error-unmatch", "--"])
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
        Ok(status) if status.code() == Some(1)
    )
}

#[cfg(test)]
mod tracks_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const FILE: &str = ".claude/settings.local.json";

    #[test]
    fn an_untracked_file_is_not_tracked_and_a_committed_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(root)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", root)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=test@example.com",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&["init", "-q"]);
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(FILE), "{}").unwrap();
        assert!(!tracks(root, Path::new(FILE)));
        git(&["add", FILE]);
        git(&["commit", "-qm", "settings"]);
        assert!(tracks(root, Path::new(FILE)));
    }

    fn shim(root: &Path, code: i32) {
        let file = root.join("git");
        fs::write(&file, format!("#!/bin/sh\n: > ran\nexit {code}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn check(root: &Path) -> bool {
        query(
            root,
            Path::new(FILE),
            crate::runner::base_command(root).env("PATH", root),
        )
    }

    #[test]
    fn outside_a_repository_nothing_is_tracked_and_git_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        shim(dir.path(), 0);
        assert!(!check(dir.path()));
        assert!(!dir.path().join("ran").exists());
    }

    #[test]
    fn a_git_that_fails_counts_the_file_as_tracked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        assert!(check(root));
        shim(root, 128);
        assert!(check(root));
        assert!(root.join("ran").exists());
        shim(root, 1);
        assert!(!check(root));
    }
}
