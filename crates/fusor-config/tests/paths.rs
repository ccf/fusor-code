//! The tasks root: where it defaults to, and the placement checks (Rulings 41 and 76).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, StdFs, TasksDirError};
use tempfile::TempDir;

struct Tree {
    _dir: TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Tree {
    fn new() -> Self {
        Self::in_dir(TempDir::new().unwrap())
    }

    fn in_dir(dir: TempDir) -> Self {
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        for d in [home.join(".claude"), home.join(".fusor"), repo.join(".git")] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            _dir: dir,
            home,
            repo,
        }
    }

    fn paths(&self, extra: &[(&str, &str)]) -> ConfigPaths {
        let mut env = BTreeMap::from([("HOME".to_string(), self.home.display().to_string())]);
        for (k, v) in extra {
            env.insert((*k).to_string(), (*v).to_string());
        }
        ConfigPaths::from_env(&env, &self.repo, &StdFs::new(&BTreeMap::new()))
    }
}

#[test]
fn tasks_dir_defaults_outside_fusor_dir() {
    let t = Tree::new();
    let default = t.paths(&[]);
    assert_eq!(
        default.tasks_dir,
        t.home.join(".local/state/fusor/tasks"),
        "~/.local/state/fusor/tasks without either variable"
    );
    assert!(!default.tasks_dir.starts_with(&default.fusor_dir));

    let xdg = t.paths(&[("XDG_STATE_HOME", "/st")]);
    assert_eq!(xdg.tasks_dir, PathBuf::from("/st/fusor/tasks"));

    let explicit = t.paths(&[("XDG_STATE_HOME", "/st"), ("FUSOR_TASKS_DIR", "/t/tasks")]);
    assert_eq!(
        explicit.tasks_dir,
        PathBuf::from("/t/tasks"),
        "FUSOR_TASKS_DIR wins"
    );

    // A relative value is ignored, as the XDG spec says for XDG_STATE_HOME.
    let relative = t.paths(&[("XDG_STATE_HOME", "st"), ("FUSOR_TASKS_DIR", "tasks")]);
    assert_eq!(relative.tasks_dir, t.home.join(".local/state/fusor/tasks"));
    let relative_tasks = t.paths(&[("XDG_STATE_HOME", "/st"), ("FUSOR_TASKS_DIR", "tasks")]);
    assert_eq!(relative_tasks.tasks_dir, PathBuf::from("/st/fusor/tasks"));
    let empty = t.paths(&[("FUSOR_TASKS_DIR", "")]);
    assert_eq!(empty.tasks_dir, t.home.join(".local/state/fusor/tasks"));
}

fn overlap(r: Result<PathBuf, TasksDirError>) -> (PathBuf, String) {
    match r {
        Err(e @ TasksDirError::Overlap { .. }) => {
            let TasksDirError::Overlap { ref other, .. } = e else {
                unreachable!()
            };
            (other.clone(), e.to_string())
        }
        other => panic!("expected an overlap, got {other:?}"),
    }
}

#[test]
fn preview_never_creates_a_tasks_root_even_when_misplaced() {
    let t = Tree::new();
    let paths = t.paths(&[]);
    paths.preview_tasks_dir(&t.repo).unwrap();
    assert!(!paths.tasks_dir.exists());
    let inside = t.repo.join("sub/tasks");
    let paths = t.paths(&[("FUSOR_TASKS_DIR", inside.to_str().unwrap())]);
    overlap(paths.preview_tasks_dir(&t.repo));
    overlap(paths.check_tasks_dir(&t.repo));
    assert!(!t.repo.join("sub").exists());
}

#[test]
fn check_tasks_dir_refuses_overlaps() {
    let t = Tree::new();
    let fusor = t.home.join(".fusor");
    let claude = t.home.join(".claude");
    for (root, other) in [
        (fusor.join("tasks"), &fusor),
        (claude.join("tasks"), &claude),
        (t.repo.join(".tasks"), &t.repo),
        // A root that contains fusor_dir.
        (t.home.clone(), &fusor),
    ] {
        let paths = t.paths(&[("FUSOR_TASKS_DIR", root.to_str().unwrap())]);
        let (named, msg) = overlap(paths.check_tasks_dir(&t.repo));
        assert_eq!(&named, other, "{msg}");
        assert!(msg.contains("FUSOR_TASKS_DIR"), "names the setting: {msg}");
        assert!(msg.contains(&other.display().to_string()), "{msg}");
    }

    let paths = t.paths(&[]);
    let root = paths.check_tasks_dir(&t.repo).expect("the default is fine");
    assert_eq!(root, paths.tasks_dir.canonicalize().unwrap());
    let mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "the tasks root is created private");
}

#[test]
fn check_tasks_dir_sees_through_symlinks() {
    let t = Tree::new();
    let target = t.repo.join(".tasks");
    fs::create_dir_all(&target).unwrap();
    let link = t.home.join("tasks-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let paths = t.paths(&[("FUSOR_TASKS_DIR", link.to_str().unwrap())]);
    let (named, _) = overlap(paths.check_tasks_dir(&t.repo));
    assert_eq!(named, t.repo);

    // A user repo given through a link is seen through too.
    let repo_link = t.home.join("repo-link");
    std::os::unix::fs::symlink(&t.repo, &repo_link).unwrap();
    let inside = t.repo.join("sub/tasks");
    let paths = t.paths(&[("FUSOR_TASKS_DIR", inside.to_str().unwrap())]);
    let (named, _) = overlap(paths.check_tasks_dir(&repo_link));
    assert_eq!(named, t.repo);

    // macOS: `/tmp` is a link to `/private/tmp`, so a root under `/tmp` and a repo under
    // `/private/tmp` overlap.
    if cfg!(target_os = "macos") {
        let dir = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
        let name = dir.path().file_name().unwrap().to_owned();
        let t = Tree::in_dir(dir);
        let under_tmp = Path::new("/tmp").join(&name).join("repo/tasks");
        let repo_private = Path::new("/private/tmp").join(&name).join("repo");
        let paths = t.paths(&[("FUSOR_TASKS_DIR", under_tmp.to_str().unwrap())]);
        let (named, _) = overlap(paths.check_tasks_dir(&repo_private));
        assert_eq!(named, repo_private);
    }
}
