//! Fixtures for fusor-git's tests: throwaway repos under a temp dir, with a fixture `HOME`
//! (its own `.gitconfig`) and no system config, so no test reads or writes the real user's git
//! config or repos.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fusor_git::{UserEnv, UserRepo};
use fusor_protocol::task::GitSha;
use tempfile::TempDir;

pub struct Fixture {
    _tmp: TempDir,
    /// The canonical temp root, so macOS's `/var` alias never hides a path comparison.
    pub root: PathBuf,
    /// The fixture `HOME`, holding the global `.gitconfig`.
    pub home: PathBuf,
    /// The Fusor home directory (`~/.fusor`).
    pub fusor: PathBuf,
}

impl Fixture {
    pub fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let fusor = root.join("fusor");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&fusor).unwrap();
        Fixture {
            _tmp: tmp,
            root,
            home,
            fusor,
        }
    }

    /// Runs git as the fixture user: the fixture `HOME`, no system config, a fixed identity.
    pub fn git_output(&self, dir: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new("git");
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            // A commit starts background maintenance, whose lock file comes and goes in `.git`
            // while a test compares the repo before and after.
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env("GIT_CONFIG_KEY_1", "gc.auto")
            .env("GIT_CONFIG_VALUE_1", "0")
            .current_dir(dir)
            .args(args);
        cmd.output().unwrap()
    }

    /// Runs git as the fixture user and returns trimmed stdout, panicking on failure.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.git_output(dir, args);
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }

    /// Writes the fixture's global `.gitconfig`.
    pub fn global_config(&self, text: &str) {
        fs::write(self.home.join(".gitconfig"), text).unwrap();
    }

    /// A new repo at `<root>/<name>` with one commit holding `README.md` and `src/lib.rs`.
    pub fn user_repo(&self, name: &str) -> PathBuf {
        self.user_repo_with(name, &[])
    }

    /// A new repo at `<root>/<name>`, made with `git init` plus `init_args`, with one commit.
    pub fn user_repo_with(&self, name: &str, init_args: &[&str]) -> PathBuf {
        let dir = self.root.join(name);
        let mut args = vec!["init", "-q", "-b", "main"];
        args.extend_from_slice(init_args);
        args.push(dir.to_str().unwrap());
        self.git(&self.root, &args);
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        self.git(&dir, &["add", "-A"]);
        self.git(&dir, &["commit", "-q", "-m", "first"]);
        dir
    }

    /// Adds a commit touching `file` in `repo`.
    pub fn commit(&self, repo: &Path, file: &str, text: &str) -> GitSha {
        let path = repo.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        self.git(repo, &["add", "-A"]);
        self.git(repo, &["commit", "-q", "-m", file]);
        self.head(repo)
    }

    pub fn head(&self, repo: &Path) -> GitSha {
        GitSha::parse(&self.git(repo, &["rev-parse", "HEAD"])).unwrap()
    }

    /// The user's view of the repo, with global config from the fixture `HOME`.
    pub fn discover(&self, repo: &Path) -> UserRepo {
        UserRepo::discover_with(repo, UserEnv::isolated(&self.home)).unwrap()
    }

    /// `git for-each-ref` in a bare repo, as `<sha> <ref>` lines.
    pub fn refs(&self, git_dir: &Path) -> Vec<String> {
        let out = self.git(
            &self.root,
            &[
                &format!("--git-dir={}", git_dir.display()),
                "for-each-ref",
                "--format=%(objectname) %(refname)",
            ],
        );
        out.lines().map(str::to_owned).collect()
    }

    /// Runs git against `git_dir` with no work tree, panicking on failure.
    pub fn git_dir(&self, git_dir: &Path, args: &[&str]) -> String {
        let mut all = vec![format!("--git-dir={}", git_dir.display())];
        all.extend(args.iter().map(|a| a.to_string()));
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        self.git(&self.root, &all)
    }
}

/// Set in a test binary re-run by [`rerun_in_child`].
pub const CHILD_ENV: &str = "FUSOR_GIT_TEST_CHILD";

/// True in the child process that [`rerun_in_child`] starts.
pub fn is_child() -> bool {
    std::env::var_os(CHILD_ENV).is_some()
}

/// Re-runs this test binary's test `name` alone in a child process with `env` added, so a
/// test can run the crate under a process environment (`GIT_DIR`, `PATH`) that threads of one
/// binary cannot safely set. Panics if the child's test fails.
pub fn rerun_in_child(name: &str, env: &[(&str, std::ffi::OsString)]) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "child test {name} failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
