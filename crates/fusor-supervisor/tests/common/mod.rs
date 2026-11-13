//! Fixtures for the gate and packet tests: a throwaway user repo with a fixture `HOME`, its
//! harness repo, commits written straight into the harness repo, and a tasks root.

#![allow(dead_code)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fusor_git::{HarnessRepo, TasksRoot, UserEnv, UserRepo};
use fusor_protocol::task::{AcceptanceCommand, Budget, Capabilities, GitSha, TaskBrief, TaskKind};
use tempfile::TempDir;

pub struct Fx {
    _tmp: TempDir,
    /// The canonical temp root.
    pub root: PathBuf,
    pub home: PathBuf,
    pub user: PathBuf,
    pub h: Arc<HarnessRepo>,
    /// The user repo's head, fed into the harness repo.
    pub base: GitSha,
    pub tasks: TasksRoot,
    /// A random session name, so marks and pins never meet another test's.
    pub session: String,
    n: Cell<u32>,
}

impl Fx {
    pub fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let home = root.join("home");
        let fusor = root.join("fusor");
        let user = root.join("user");
        for d in [&home, &fusor, &root.join("tasks")] {
            fs::create_dir_all(d).unwrap();
        }
        git(
            &home,
            &root,
            &["init", "-q", "-b", "main", user.to_str().unwrap()],
        );
        fs::write(user.join("README.md"), "hello\n").unwrap();
        git(&home, &user, &["add", "-A"]);
        git(&home, &user, &["commit", "-q", "-m", "first"]);
        let repo = UserRepo::discover_with(&user, UserEnv::isolated(&home)).unwrap();
        let h = Arc::new(HarnessRepo::open_or_create(&fusor, &repo).unwrap());
        let base = GitSha::parse(&git(&home, &user, &["rev-parse", "HEAD"])).unwrap();
        let tasks = TasksRoot::open(&root.join("tasks")).unwrap();
        let session = format!("s{:016x}", {
            use std::hash::{BuildHasher, RandomState};
            RandomState::new().hash_one(std::time::SystemTime::now())
        });
        fs::create_dir(tasks.path().join(&session)).unwrap();
        Fx {
            _tmp: tmp,
            root,
            home,
            user,
            h,
            base,
            tasks,
            session,
            n: Cell::new(0),
        }
    }

    /// A commit on `parent` writing each `(path, Some(text))` and deleting each
    /// `(path, None)`, on a fresh ref under `refs/fusor/test/`.
    pub fn commit(&self, parent: &GitSha, files: &[(&str, Option<&str>)]) -> GitSha {
        let with_modes: Vec<(&str, Option<(u32, &str)>)> = files
            .iter()
            .map(|(p, t)| (*p, t.map(|t| (0o100644, t))))
            .collect();
        self.commit_modes(parent, &with_modes)
    }

    /// As [`Fx::commit`], with each file's mode (`0o100644`, `0o100755` or `0o120000`).
    pub fn commit_modes(&self, parent: &GitSha, files: &[(&str, Option<(u32, &str)>)]) -> GitSha {
        let n = self.n.get() + 1;
        self.n.set(n);
        let name = format!("refs/fusor/test/{}/{n}", self.session);
        let mut s = format!(
            "commit {name}\ncommitter T <t@example.com> 0 +0000\ndata 1\n\nfrom {parent}\n"
        );
        for (path, file) in files {
            match file {
                Some((mode, t)) => s.push_str(&format!(
                    "M {mode:o} inline \"{path}\"\ndata {}\n{t}\n",
                    t.len()
                )),
                None => s.push_str(&format!("D \"{path}\"\n")),
            }
        }
        self.h.fast_import(s.as_bytes()).unwrap();
        self.h.resolve(&name).unwrap().unwrap()
    }

    /// The content of `path` at `commit`, if any.
    pub fn blob_at(&self, commit: &GitSha, path: &str) -> Option<String> {
        self.h
            .ls_tree(commit)
            .unwrap()
            .into_iter()
            .find(|e| e.path == Path::new(path))
            .map(|e| String::from_utf8(self.h.read_blob(&e.sha).unwrap()).unwrap())
    }

    /// `<tasks root>/<session>`.
    pub fn session_dir(&self) -> PathBuf {
        self.tasks.path().join(&self.session)
    }

    /// The environment gates are built from: `PATH` and the fixture `HOME`.
    pub fn parent_env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PATH".into(), std::env::var("PATH").unwrap()),
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
        ])
    }

    /// The user repo's `HEAD` and every ref, as `git for-each-ref` prints them.
    pub fn user_state(&self) -> String {
        let head = git(&self.home, &self.user, &["rev-parse", "HEAD"]);
        let refs = git(&self.home, &self.user, &["for-each-ref"]);
        format!("{head}\n{refs}")
    }
}

/// Runs git as the fixture user in `dir`, returning trimmed stdout and panicking on failure.
pub fn git(home: &Path, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// An Edit brief over `files`, with `acceptance` (each with a 30-second timeout).
pub fn brief(files: &[&str], acceptance: &[&str], may_edit_tests: bool) -> TaskBrief {
    TaskBrief {
        kind: TaskKind::Edit,
        goal: "do it".into(),
        files: files.iter().map(PathBuf::from).collect(),
        constraints: vec![],
        acceptance: acceptance.iter().map(|c| cmd(c, 30)).collect(),
        may_edit_tests,
        capabilities: Capabilities::default(),
        budget: Budget {
            usd_cents: 100,
            wall_clock_s: 600,
        },
        hints: vec![],
    }
}

pub fn cmd(command: &str, timeout_s: u32) -> AcceptanceCommand {
    AcceptanceCommand {
        command: command.into(),
        timeout_s,
    }
}
