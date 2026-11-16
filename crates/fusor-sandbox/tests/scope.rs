//! Scopes, the environment allowlist and widening (Rulings S15, S16, S19 and S21).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use fusor_config::SandboxSettings;
use fusor_protocol::task::TaskId;
use fusor_sandbox::env::{RealHomes, sandbox_env};
use fusor_sandbox::widen::{Access, NotWidenedReason, Operand, Widen, widen_for, widen_operands};
use fusor_sandbox::{
    FixedDenies, LeadScopeInputs, ProxyEndpoint, ReadOnly, ScopeKind, ScopePolicy, SharedReads,
    UserGitDirs,
};
use tempfile::TempDir;

/// A canonical scratch directory with a fake home inside it.
struct Fx {
    _tmp: TempDir,
    base: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(base.join("home")).unwrap();
        Fx { _tmp: tmp, base }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.base.join(rel)
    }

    fn home(&self) -> PathBuf {
        self.p("home")
    }

    fn tasks(&self) -> PathBuf {
        self.p("home/.local/state/fusor/tasks")
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn file(&self, rel: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "x").unwrap();
        p
    }

    fn fixed(&self) -> FixedDenies {
        let home = self.home();
        FixedDenies::new(
            &home,
            &home.join(".fusor"),
            &home.join(".claude"),
            &self.tasks(),
        )
    }

    fn shared(&self, settings: &SandboxSettings) -> SharedReads {
        SharedReads::new(&self.home(), settings)
    }

    /// A task directory `<tasks>/s1/t3` holding `work/.git`, and the harness objects.
    fn task(&self) -> (PathBuf, PathBuf) {
        self.dir("home/.local/state/fusor/tasks/s1/t3/work/.git/hooks");
        self.file("home/.local/state/fusor/tasks/s1/t3/work/.git/config");
        self.file("home/.local/state/fusor/tasks/s1/t3/work/src/a.rs");
        self.dir("home/.local/state/fusor/tasks/s1/t4/work");
        let objects = self.dir("home/.fusor/repos/h.git/objects/ab");
        self.file("home/.fusor/repos/h.git/config");
        self.file("home/.fusor/settings.json");
        (
            self.p("home/.local/state/fusor/tasks/s1/t3"),
            objects.parent().unwrap().to_path_buf(),
        )
    }

    /// A plain repository at `proj` with the usual git directory entries.
    fn plain_repo(&self) -> PathBuf {
        for d in [
            "proj/.git/hooks",
            "proj/.git/objects/ab",
            "proj/.git/refs/heads",
        ] {
            self.dir(d);
        }
        for f in [
            "proj/.git/config",
            "proj/.git/HEAD",
            "proj/.git/index",
            "proj/src/a.rs",
        ] {
            self.file(f);
        }
        self.p("proj")
    }

    fn lead_inputs(&self, root: &Path, git_dirs: Option<UserGitDirs>) -> LeadScopeInputs {
        LeadScopeInputs {
            project_root: root.to_path_buf(),
            write_roots: vec![],
            git_dirs,
            hooks_path: None,
            git_targets: vec![],
            nested_git: vec![],
            git_config_reads: vec![],
            home: self.home(),
            masks: vec![],
            missing: vec![],
        }
    }
}

fn plain_git(root: &Path) -> UserGitDirs {
    UserGitDirs {
        common: root.join(".git"),
        worktree: None,
        entry: root.join(".git"),
        entry_is_file: false,
    }
}

fn settings() -> SandboxSettings {
    SandboxSettings::default()
}

fn all_paths(s: &ScopePolicy) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = s.read.iter().chain(&s.write).cloned().collect();
    out.extend(s.read_only.iter().map(|r| match r {
        ReadOnly::Subpath(p) | ReadOnly::Literal(p) | ReadOnly::GitEntry(p) => p.clone(),
    }));
    out.extend(
        s.masks
            .iter()
            .chain(&s.ancestors)
            .chain(&s.fixed_denies)
            .cloned(),
    );
    out
}

/// Every path that exists is emitted in its canonical form; a protected link is also listed
/// as the link itself, its directory canonical.
fn assert_canonical(s: &ScopePolicy) {
    for p in all_paths(s) {
        let is_link = fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
        if is_link {
            let parent = fs::canonicalize(p.parent().unwrap()).unwrap();
            assert_eq!(
                parent.join(p.file_name().unwrap()),
                p,
                "link's directory not canonical"
            );
        } else if let Ok(c) = fs::canonicalize(&p) {
            assert_eq!(c, p, "not canonical");
        }
    }
}

#[test]
fn sidekick_scope_reads_task_dir_objects_and_shared_set_only() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    fx.dir("home/.cargo/registry/index");
    fx.file("home/notes.txt");
    let outside = fx.file("elsewhere/file");
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );

    assert_eq!(s.kind, ScopeKind::Sidekick { task: TaskId(3) });
    assert_eq!(s.write, vec![task.clone()]);
    assert!(s.readable(&task.join("work/src/a.rs")));
    assert!(s.writable(&task.join("work/src/a.rs")));
    assert!(s.writable(&task.join("work/src/new.rs")));
    assert!(s.readable(&objects.join("ab/cdef")));
    assert!(!s.writable(&objects.join("ab/cdef")));
    assert!(s.readable(&fx.p("home/.cargo/registry/index/x")));
    assert!(!s.writable(&fx.p("home/.cargo/registry/index/x")));
    assert!(!s.readable(&outside));
    assert!(!s.readable(&fx.p("home/notes.txt")));
    assert!(!s.readable(&fx.p("home/.local/state/fusor/tasks/s1/t4/work/x")));
    assert!(!s.readable(&fx.p("home/.fusor/settings.json")));
    assert!(!s.readable(&fx.p("home/.fusor/repos/h.git/config")));
    assert!(s.fixed_denies.contains(&fx.tasks()));
    assert!(s.fixed_denies.contains(&fx.p("home/.fusor")));
    assert!(s.absent_must_stay.is_empty() && s.git_entry_id.is_empty());
    assert_canonical(&s);
}

#[test]
fn sidekick_scope_makes_the_whole_git_entry_read_only() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let shared = fx.shared(&settings());
    let s = ScopePolicy::sidekick(&task, &objects, &shared, vec![], &fx.fixed());
    let git = task.join("work/.git");

    assert!(s.read_only.contains(&ReadOnly::Subpath(git.clone())));
    for p in [
        "",
        "hooks/pre-commit",
        "config",
        "commondir",
        "objects/info/alternates",
        "shallow",
        "modules/x/hooks/y",
    ] {
        let p = if p.is_empty() {
            git.clone()
        } else {
            git.join(p)
        };
        assert!(!s.writable(&p), "{p:?} writable");
    }
    assert!(s.readable(&git.join("HEAD")));
    // `<task>/work` cannot be renamed, but files beneath it can be written.
    assert_eq!(s.ancestors, vec![task.join("work")]);
    assert!(!s.writable(&task.join("work")));
    assert!(s.writable(&task.join("work/new.rs")));

    // A gate run is scoped the same way.
    let run = fx.dir("home/.local/state/fusor/tasks/s1/.gates/2/work/.git");
    let run = run.parent().unwrap().parent().unwrap().to_path_buf();
    let g = ScopePolicy::gate(&run, &objects, &shared, vec![], &fx.fixed());
    assert_eq!(g.kind, ScopeKind::Gate { n: 2 });
    assert_eq!(g.write, vec![run.clone()]);
    assert!(
        g.read_only
            .contains(&ReadOnly::Subpath(run.join("work/.git")))
    );
    assert!(!g.writable(&run.join("work/.git/hooks/x")));
    assert!(g.writable(&run.join("work/x")));
    assert_eq!(g.ancestors, vec![run.join("work")]);
    assert!(!g.readable(&task.join("work/src/a.rs")));
}

#[test]
fn lead_scope_writes_project_root_and_write_roots() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let (task, _) = fx.task();
    let takeover = task.join("work");
    fx.file("elsewhere/x");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.write_roots = vec![takeover.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());

    assert_eq!(s.kind, ScopeKind::Lead);
    assert!(s.write.contains(&root) && s.write.contains(&takeover));
    assert!(s.writable(&root.join("src/a.rs")));
    assert!(s.writable(&root.join("new/b.rs")));
    assert!(s.readable(&root.join("src/a.rs")));
    assert!(s.writable(&takeover.join("src/a.rs")));
    // The takeover's own `.git` is read-only whole, as a sidekick's is.
    assert!(
        s.read_only
            .contains(&ReadOnly::Subpath(takeover.join(".git")))
    );
    assert!(!s.writable(&takeover.join(".git/hooks/x")));
    assert!(!s.readable(&fx.p("home/.local/state/fusor/tasks/s1/t4/work/x")));
    assert!(!s.readable(&fx.p("elsewhere/x")));
    assert!(!s.writable(&fx.p("elsewhere/x")));
    assert_canonical(&s);
}

#[test]
fn lead_scope_makes_the_user_repos_git_hooks_and_config_read_only() {
    let fx = Fx::new();
    let shared = fx.shared(&settings());

    // A plain repository.
    let root = fx.plain_repo();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared,
        &fx.fixed(),
    );
    let git = root.join(".git");
    for p in [
        "hooks/pre-commit",
        "config",
        "config.worktree",
        "commondir",
        "modules/x/config",
        "worktrees/x/HEAD",
    ] {
        assert!(!s.writable(&git.join(p)), "{p} writable");
    }
    assert!(!s.writable(&git), ".git itself can be renamed");
    assert!(s.read_only.contains(&ReadOnly::GitEntry(git.clone())));
    for p in [
        "objects/ab/cd",
        "index",
        "index.lock",
        "COMMIT_EDITMSG",
        "HEAD",
        "refs/heads/main",
        "logs/HEAD",
    ] {
        assert!(s.writable(&git.join(p)), "{p} not writable");
    }

    // A linked worktree: the common directory is writable with the same read-only entries;
    // the root's own per-worktree directory is writable whole but for three files; the rest
    // of `worktrees/` is read-only; the gitfile is read-only.
    let common = fx.dir("main/.git");
    fx.dir("main/.git/hooks");
    fx.file("main/.git/config");
    fx.dir("main/.git/objects");
    let wt = fx.dir("main/.git/worktrees/wt1");
    for f in ["commondir", "gitdir", "HEAD", "index"] {
        fx.file(&format!("main/.git/worktrees/wt1/{f}"));
    }
    fx.file("main/.git/worktrees/other/HEAD");
    let wroot = fx.dir("wt1");
    let gitfile = fx.file("wt1/.git");
    let dirs = UserGitDirs {
        common: common.clone(),
        worktree: Some(wt.clone()),
        entry: gitfile.clone(),
        entry_is_file: true,
    };
    let s = ScopePolicy::lead(&fx.lead_inputs(&wroot, Some(dirs)), &shared, &fx.fixed());
    assert!(s.write.contains(&common) && s.write.contains(&wt) && s.write.contains(&wroot));
    assert!(s.writable(&common.join("objects/ab/cd")));
    assert!(s.writable(&common.join("refs/heads/topic")));
    for p in [
        "hooks/x",
        "config",
        "config.worktree",
        "commondir",
        "modules/x/config",
        "worktrees/other/HEAD",
        "worktrees/new/gitdir",
    ] {
        assert!(!s.writable(&common.join(p)), "common {p} writable");
    }
    for p in [
        "COMMIT_EDITMSG",
        "index",
        "index.lock",
        "HEAD",
        "HEAD.lock",
        "FETCH_HEAD",
        "rebase-merge/x",
    ] {
        assert!(s.writable(&wt.join(p)), "own worktree {p} not writable");
    }
    for p in ["commondir", "gitdir", "config.worktree"] {
        assert!(!s.writable(&wt.join(p)), "own worktree {p} writable");
    }
    assert!(
        !s.writable(&wt),
        "own per-worktree directory can be renamed"
    );
    assert!(s.read_only.contains(&ReadOnly::Literal(gitfile.clone())));
    assert!(!s.writable(&gitfile));
    assert!(s.writable(&wroot.join("src/x.rs")));
    // The tamper baseline holds the gitfile and the common directory.
    for id in [&gitfile, &common] {
        let m = fs::symlink_metadata(id).unwrap();
        assert!(
            s.git_entry_id.contains(&(id.clone(), m.dev(), m.ino())),
            "{id:?} not in the baseline"
        );
    }
    assert_canonical(&s);

    // A submodule's git directory under `modules/`.
    fx.dir("proj/.git/modules/x/hooks");
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared,
        &fx.fixed(),
    );
    assert!(!s.writable(&root.join(".git/modules/x/hooks/post-checkout")));
    assert!(!s.writable(&root.join(".git/modules/x/config")));
}

#[test]
fn lead_scope_protects_core_hooks_path_and_nested_repos() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let husky = fx.dir("proj/.husky/_");
    fx.file("proj/.husky/pre-commit");
    fx.file("proj/vendor/x/.git/config");
    fx.file("proj/vendor/x/file.c");
    let shared = fx.shared(&settings());

    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(husky.clone());
    inputs.nested_git = vec![root.join("vendor/x/.git")];
    let s = ScopePolicy::lead(&inputs, &shared, &fx.fixed());
    assert!(s.read_only.contains(&ReadOnly::Subpath(husky.clone())));
    assert!(!s.writable(&husky.join("pre-commit")));
    assert!(!s.writable(&husky));
    assert!(
        !s.writable(&root.join(".husky")),
        "the hooks path's parent can be renamed"
    );
    assert!(s.writable(&root.join(".husky/pre-commit")));
    assert!(!s.writable(&root.join("vendor/x/.git")));
    assert!(!s.writable(&root.join("vendor/x/.git/hooks/post-merge")));
    assert!(s.writable(&root.join("vendor/x/file.c")));
    for a in ["proj/.husky", "proj/vendor", "proj/vendor/x"] {
        assert!(s.ancestors.contains(&fx.p(a)), "{a} not in ancestors");
    }
    assert!(!s.absent_must_stay.contains(&husky));

    // A configured hooks path that does not exist yet is never left creatable.
    let absent = root.join(".hooks-later/_");
    inputs.hooks_path = Some(absent.clone());
    let s = ScopePolicy::lead(&inputs, &shared, &fx.fixed());
    assert!(s.absent_must_stay.contains(&absent));
    assert!(!s.writable(&absent));
    assert!(!s.writable(&absent.join("pre-commit")));
}

#[test]
fn lead_scope_protects_resolved_hook_and_config_targets() {
    let fx = Fx::new();
    let shared = fx.shared(&settings());

    // `.git/hooks` is a link to an in-tree directory.
    let root = fx.plain_repo();
    fs::remove_dir(root.join(".git/hooks")).unwrap();
    fx.file("proj/githooks/pre-push");
    symlink("../githooks", root.join(".git/hooks")).unwrap();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared,
        &fx.fixed(),
    );
    assert!(
        s.read_only
            .contains(&ReadOnly::Subpath(root.join("githooks")))
    );
    assert!(!s.writable(&root.join("githooks/pre-push")));
    assert!(
        !s.writable(&root.join(".git/hooks")),
        "the hooks link can be replaced"
    );
    assert!(s.writable(&root.join("src/a.rs")));

    // A link inside `hooks/` to an in-tree file; a repo-included config and a command-valued
    // setting's program, given as resolved targets (here through a link to the root).
    let fx = Fx::new();
    let root = fx.plain_repo();
    let script = fx.file("proj/scripts/pre-commit.sh");
    fx.file("proj/scripts/other.sh");
    symlink(&script, root.join(".git/hooks/pre-commit")).unwrap();
    fx.file("proj/.gitconfig");
    fx.file("proj/fsmon.sh");
    symlink(&root, fx.p("alias")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_targets = vec![fx.p("alias/.gitconfig"), fx.p("alias/fsmon.sh")];
    let s = ScopePolicy::lead(&inputs, &shared, &fx.fixed());
    assert!(!s.writable(&script));
    assert!(s.writable(&root.join("scripts/other.sh")));
    assert!(!s.writable(&root.join(".gitconfig")));
    assert!(!s.writable(&root.join("fsmon.sh")));
    assert!(s.readable(&root.join("fsmon.sh")));
    assert_canonical(&s);
}

#[test]
fn lead_scope_protects_the_targets_of_dangling_hook_links() {
    let shared = |fx: &Fx| fx.shared(&settings());

    // `.git/hooks` links to a directory the checked-out branch lacks.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fs::remove_dir(root.join(".git/hooks")).unwrap();
    symlink("../githooks", root.join(".git/hooks")).unwrap();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared(&fx),
        &fx.fixed(),
    );
    assert!(!s.writable(&root.join("githooks")));
    assert!(!s.writable(&root.join("githooks/pre-commit")));
    assert!(s.absent_must_stay.contains(&root.join("githooks")));
    assert!(s.writable(&root.join("src/a.rs")));

    // A link inside `hooks/` to a script that was renamed away.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fx.file("proj/scripts/other.sh");
    symlink(
        "../../scripts/pre-commit",
        root.join(".git/hooks/pre-commit"),
    )
    .unwrap();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared(&fx),
        &fx.fixed(),
    );
    assert!(!s.writable(&root.join("scripts/pre-commit")));
    assert!(
        s.absent_must_stay
            .contains(&root.join("scripts/pre-commit"))
    );
    assert!(s.writable(&root.join("scripts/other.sh")));

    // `core.hooksPath` is a link to a directory that does not exist, through two hops.
    let fx = Fx::new();
    let root = fx.plain_repo();
    symlink("husky-mid", root.join(".husky")).unwrap();
    symlink("husky-real", root.join("husky-mid")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(root.join(".husky"));
    let s = ScopePolicy::lead(&inputs, &shared(&fx), &fx.fixed());
    assert!(!s.writable(&root.join("husky-real/pre-commit")));
    assert!(!s.writable(&root.join("husky-real")));
    assert!(s.absent_must_stay.contains(&root.join("husky-real")));
    assert!(s.writable(&root.join("src/a.rs")));

    // A link chain that cannot be followed fails closed: no write roots.
    let fx = Fx::new();
    let root = fx.plain_repo();
    symlink("loop-b", root.join("loop-a")).unwrap();
    symlink("loop-a", root.join("loop-b")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(root.join("loop-a"));
    let mut s = ScopePolicy::lead(&inputs, &shared(&fx), &fx.fixed());
    assert!(s.write.is_empty());
    assert!(s.writes_withheld());
    assert!(!s.writable(&root.join("src/a.rs")));
    assert!(s.readable(&root.join("src/a.rs")));
    assert!(s.mask_roots.contains(&root));
    // The git entries stay listed, and the baseline stays whole.
    assert!(
        s.read_only
            .contains(&ReadOnly::Subpath(root.join(".git/hooks")))
    );
    assert!(s.absent_must_stay.contains(&root.join(".git/commondir")));
    // No widening grants a write while the scope cannot tell what to protect: not the root,
    // not a git entry, not a path outside the root.
    let out = fx.dir("out");
    let ops = [
        op(".", Access::Write, true),
        op(".git/hooks/pre-commit", Access::Write, true),
        op(&out.to_string_lossy(), Access::Write, true),
    ];
    let w = widen_operands(&ops, std::slice::from_ref(&root), &root, &s);
    assert!(w.write.is_empty(), "{:?}", w.write);
    assert_eq!(w.not_widened.len(), 3);
    assert!(
        w.not_widened
            .iter()
            .all(|n| n.reason == NotWidenedReason::Protected)
    );
    let w = Widen {
        read: vec![],
        write: vec![
            root.clone(),
            root.join(".git/hooks/pre-commit"),
            out.clone(),
        ],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![]);
    assert_eq!(refused.len(), 3);
    assert!(s.write.is_empty());
    for p in [
        root.join(".git/hooks/pre-commit"),
        root.join(".git/config"),
        root.join("src/a.rs"),
        out.join("x"),
    ] {
        assert!(!s.writable(&p), "{p:?} writable after widening");
    }
    // Reads still widen.
    let w = Widen {
        read: vec![out.clone()],
        write: vec![],
        not_widened: vec![],
    };
    assert!(s.widen(&w, vec![]).is_empty());
    assert!(s.readable(&out.join("x")));
}

#[test]
fn lead_scope_protects_git_config_reads_through_dangling_links_and_absent_includes() {
    let shared = |fx: &Fx| fx.shared(&settings());
    let dotfiles_repo = |fx: &Fx| {
        let root = fx.dir("home/dotfiles");
        fx.dir("home/dotfiles/.git/hooks");
        fx.file("home/dotfiles/.git/HEAD");
        fx.file("home/dotfiles/.git/config");
        root
    };

    // (i) `~/.gitconfig` links into the project root, to a file that does not exist.
    let fx = Fx::new();
    let root = dotfiles_repo(&fx);
    symlink("dotfiles/gitconfig", fx.p("home/.gitconfig")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_config_reads = vec![fx.p("home/.gitconfig")];
    let s = ScopePolicy::lead(&inputs, &shared(&fx), &fx.fixed());
    assert!(!s.writable(&root.join("gitconfig")));
    assert!(s.absent_must_stay.contains(&root.join("gitconfig")));
    assert!(s.writable(&root.join("other")));

    // (ii) an include links to a target that does not exist; (iii) an include that does
    // not exist.
    let fx = Fx::new();
    let root = dotfiles_repo(&fx);
    fs::write(
        root.join("gitconfig"),
        "[include]\n\tpath = ~/dotfiles/work.inc\n\tpath = ~/dotfiles/local.gitconfig\n",
    )
    .unwrap();
    symlink("work-real.inc", root.join("work.inc")).unwrap();
    symlink("dotfiles/gitconfig", fx.p("home/.gitconfig")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_config_reads = vec![fx.p("home/.gitconfig")];
    let s = ScopePolicy::lead(&inputs, &shared(&fx), &fx.fixed());
    assert!(!s.writable(&root.join("gitconfig")));
    assert!(!s.writable(&root.join("work-real.inc")));
    assert!(s.absent_must_stay.contains(&root.join("work-real.inc")));
    assert!(!s.writable(&root.join("local.gitconfig")));
    assert!(s.absent_must_stay.contains(&root.join("local.gitconfig")));
    assert!(s.writable(&root.join("other")));
    assert!(!s.writes_withheld());

    // An include whose link chain loops, or that names another user's home or git's
    // install prefix, cannot be followed: the scope gets no write roots.
    for (looped, value) in [
        (true, "~/dotfiles/loop-a"),
        (false, "~nobody/x.inc"),
        (false, "%(prefix)/etc/x.inc"),
    ] {
        let fx = Fx::new();
        let root = dotfiles_repo(&fx);
        if looped {
            symlink("loop-b", root.join("loop-a")).unwrap();
            symlink("loop-a", root.join("loop-b")).unwrap();
        }
        fs::write(
            fx.p("home/.gitconfig"),
            format!("[include]\n\tpath = {value}\n"),
        )
        .unwrap();
        let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
        inputs.git_config_reads = vec![fx.p("home/.gitconfig")];
        let s = ScopePolicy::lead(&inputs, &shared(&fx), &fx.fixed());
        assert!(s.write.is_empty(), "{value}: write roots kept");
        assert!(s.writes_withheld(), "{value}");
        assert!(!s.writable(&root.join("x")), "{value}");
    }
}

#[test]
fn lead_scope_protects_entries_outside_the_roots_after_widening() {
    // A `core.hooksPath`, the git user config and the Claude directory outside the project
    // root are not in `read_only`; widening a root above them must not make them writable.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let hooks = fx.dir("shared-hooks");
    let gitconfig = fx.file("home/.gitconfig");
    let claude = fx.file("home/.claude/settings.json");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(hooks.clone());
    inputs.git_config_reads = vec![gitconfig.clone(), fx.p("home/.config/git")];
    let mut s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.read_only.contains(&ReadOnly::Subpath(hooks.clone())));
    // A direct widening of one of them is refused, before and after a root above it widens.
    let direct = Widen {
        read: vec![],
        write: vec![hooks.join("pre-commit"), gitconfig.clone()],
        not_widened: vec![],
    };
    assert_eq!(s.clone().widen(&direct, vec![]).len(), 2);
    let w = Widen {
        read: vec![],
        write: vec![fx.base.clone(), fx.home()],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![]);
    assert!(refused.is_empty(), "{refused:?}");
    assert!(s.writable(&fx.p("elsewhere/x")));
    assert!(s.writable(&fx.p("home/notes.txt")));
    for p in [
        hooks.join("pre-commit"),
        hooks.clone(),
        gitconfig.clone(),
        claude.clone(),
        fx.p("home/.config/git/config"),
    ] {
        assert!(!s.writable(&p), "{p:?} writable after widening");
    }
    assert!(s.read_only.contains(&ReadOnly::Subpath(hooks.clone())));
    assert!(s.absent_must_stay.contains(&fx.p("home/.config/git")));
    assert!(s.ancestors.contains(&fx.p("home/.claude")) || s.ancestors.contains(&fx.home()));

    assert_eq!(s.widen(&direct, vec![]).len(), 2);
}

#[test]
fn masks_and_fixed_denies_cover_the_targets_of_dangling_links() {
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    // `~/.ssh` links to a volume that is not mounted; a mask links to a file not made yet.
    symlink("keys/ssh", home.join(".ssh")).unwrap();
    symlink("secret.txt", home.join("masked-link")).unwrap();
    // Fusor's directory links to one that is not made yet.
    symlink("fusor-real", home.join(".fusor")).unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.masks = vec![home.join("masked-link")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    let key = home.join("keys/ssh/id_rsa");
    assert!(!s.readable(&key) && !s.writable(&key));
    assert!(s.masks.contains(&home.join("secret.txt")));
    assert!(!s.readable(&home.join("secret.txt")));
    assert!(!s.readable(&home.join("masked-link")));
    let settings_file = home.join("fusor-real/settings.json");
    assert!(!s.readable(&settings_file) && !s.writable(&settings_file));
    assert!(s.writable(&home.join("notes.txt")));
}

#[test]
fn lead_scope_fails_closed_on_an_unreadable_hooks_directory() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let root = fx.plain_repo();
    let hooks = root.join(".git/hooks");
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o000)).unwrap();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(s.write.is_empty());
    assert!(s.writes_withheld());
}

#[test]
fn lead_scope_expands_a_leading_tilde_in_protected_inputs_against_home() {
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    fx.dir("home/hooks");
    fx.file("home/fsmon.sh");
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.hooks_path = Some(PathBuf::from("~/hooks"));
    inputs.git_targets = vec![PathBuf::from("~/fsmon.sh")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&home.join("hooks/pre-commit")));
    assert!(!s.writable(&home.join("fsmon.sh")));
    assert!(s.writable(&home.join("notes.txt")));

    // Another user's home, or git's install prefix, cannot be resolved: no write roots.
    for h in ["~nobody/hooks", "%(prefix)/hooks"] {
        let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
        inputs.hooks_path = Some(PathBuf::from(h));
        let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
        assert!(s.writes_withheld(), "{h}");
        assert!(s.write.is_empty(), "{h}");
    }
}

#[test]
fn lead_scope_resolves_relative_protected_inputs_against_the_root() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    fx.dir("proj/.husky/_");
    fx.file("proj/fsmon.sh");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(PathBuf::from(".husky/_"));
    inputs.git_targets = vec![PathBuf::from("fsmon.sh")];
    inputs.nested_git = vec![PathBuf::from("vendor/x/.git")];
    inputs.missing = vec![PathBuf::from("later-hooks")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&root.join(".husky/_/pre-commit")));
    assert!(!s.writable(&root.join("fsmon.sh")));
    assert!(!s.writable(&root.join("vendor/x/.git/config")));
    assert!(s.absent_must_stay.contains(&root.join("later-hooks")));
    assert!(s.writable(&root.join("src/a.rs")));
}

#[test]
fn lead_scope_without_a_repo_protects_a_future_git_dir() {
    let fx = Fx::new();
    let root = fx.dir("plain");
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, None),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    assert!(s.writable(&root.join("a.txt")));
    assert!(!s.writable(&root.join(".git")));
    assert!(!s.writable(&root.join(".git/hooks/pre-commit")));
    assert!(!s.writable(&root.join(".git/config")));
    assert!(s.read_only.contains(&ReadOnly::Subpath(root.join(".git"))));
    assert!(s.absent_must_stay.contains(&root.join(".git")));
}

#[test]
fn lead_scope_records_the_tamper_baseline() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    // The caller's creation attempt left `modules/` absent.
    inputs.missing = vec![root.join(".git/modules")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    let git = root.join(".git");
    assert!(s.absent_must_stay.contains(&git.join("commondir")));
    assert!(s.absent_must_stay.contains(&git.join("config.worktree")));
    assert!(s.absent_must_stay.contains(&git.join("modules")));
    // Existing entries are bound, not listed as absent.
    assert!(!s.absent_must_stay.contains(&git.join("hooks")));
    assert!(!s.absent_must_stay.contains(&git.join("config")));
    let meta = fs::symlink_metadata(&git).unwrap();
    assert_eq!(s.git_entry_id, vec![(git.clone(), meta.dev(), meta.ino())]);
}

#[test]
fn lead_scope_keeps_every_missing_entry_in_the_baseline_in_whatever_form_it_exists() {
    // Ruling S46: a dangling link at `.git/hooks` survives the creation attempt. The link
    // itself and where it leads are both in the baseline.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fs::remove_dir(root.join(".git/hooks")).unwrap();
    symlink("../githooks", root.join(".git/hooks")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.missing = vec![root.join(".git/hooks")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(
        s.links_must_stay
            .contains(&link_text(&root.join(".git/hooks")))
    );
    assert!(s.absent_must_stay.contains(&root.join("githooks")));
    assert!(!s.writable(&root.join("githooks/pre-commit")));
    assert!(!s.writes_withheld());

    // A regular file where `modules/` belongs, given relative to the root: read-only.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fx.file("proj/.git/modules");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.missing = vec![PathBuf::from(".git/modules")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(
        s.read_only
            .contains(&ReadOnly::Subpath(root.join(".git/modules")))
    );
    assert!(!s.writable(&root.join(".git/modules")));
    assert!(!s.writes_withheld());
}

/// `link`'s current text, as the tamper check reads it.
fn link_text(link: &Path) -> (PathBuf, PathBuf) {
    (link.to_path_buf(), fs::read_link(link).unwrap())
}

/// The round-4 ruling's three states, over every list: each `absent_must_stay` path fails
/// `lstat`, each `links_must_stay` entry is a link holding exactly its text and is also a
/// `ReadOnly::Literal`, and no other read-only entry is a link (a link is never bound).
fn assert_three_states(s: &ScopePolicy) {
    for a in &s.absent_must_stay {
        assert!(
            fs::symlink_metadata(a).is_err(),
            "{a:?} exists but is listed as absent"
        );
    }
    for (l, text) in &s.links_must_stay {
        assert_eq!(&fs::read_link(l).unwrap(), text, "{l:?} text");
        assert!(
            s.read_only.contains(&ReadOnly::Literal(l.clone())),
            "{l:?} not literal"
        );
    }
    for r in &s.read_only {
        if fs::symlink_metadata(r.path()).is_ok_and(|m| m.file_type().is_symlink()) {
            assert!(
                matches!(r, ReadOnly::Literal(_)),
                "{r:?}: a link would be bound"
            );
        }
    }
}

#[test]
fn every_link_to_a_protected_entry_is_pinned_with_its_text() {
    // A resolving `.git/hooks -> ../.githooks`, which Ruling S46 does not report missing.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fs::remove_dir(root.join(".git/hooks")).unwrap();
    fx.dir("proj/.githooks");
    symlink("../.githooks", root.join(".git/hooks")).unwrap();
    // A `core.hooksPath` chain `.husky -> hooks-mid -> hooks-real`.
    fx.dir("proj/hooks-real");
    symlink("hooks-mid", root.join(".husky")).unwrap();
    symlink("hooks-real", root.join("hooks-mid")).unwrap();
    // A dangling program target.
    fx.dir("proj/tools");
    symlink("../build/fsmon", root.join("tools/fsmon")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(root.join(".husky"));
    inputs.git_targets = vec![root.join("tools/fsmon")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writes_withheld());
    for l in [".git/hooks", ".husky", "hooks-mid", "tools/fsmon"] {
        let l = root.join(l);
        assert!(
            s.links_must_stay.contains(&link_text(&l)),
            "{l:?} not pinned"
        );
        assert!(!s.writable(&l));
    }
    assert!(s.absent_must_stay.contains(&root.join("build/fsmon")));
    assert!(!s.absent_must_stay.contains(&root.join("tools/fsmon")));
    assert_three_states(&s);

    // A dangling `~/.gitconfig` with the root at home: the link is pinned, its target absent.
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    fx.dir("home/dotfiles");
    symlink("dotfiles/gitconfig", home.join(".gitconfig")).unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![home.join(".gitconfig")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(
        s.links_must_stay
            .contains(&link_text(&home.join(".gitconfig")))
    );
    assert!(
        s.absent_must_stay
            .contains(&home.join("dotfiles/gitconfig"))
    );
    assert_three_states(&s);

    // A mask and a fixed deny through a loop: every link of the loop is pinned, and since
    // each exists, none is listed as absent.
    symlink("aws-b", home.join(".aws")).unwrap();
    symlink(".aws", home.join("aws-b")).unwrap();
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    for l in [".aws", "aws-b"] {
        assert!(s.links_must_stay.contains(&link_text(&home.join(l))), "{l}");
    }
    assert_three_states(&s);
}

#[test]
fn a_missing_entry_is_listed_by_what_lstat_finds() {
    // A regular file where `modules/` belongs is simply read-only, not absent.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fx.file("proj/.git/modules");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.missing = vec![root.join(".git/modules")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.absent_must_stay.contains(&root.join(".git/modules")));
    assert!(
        s.read_only
            .contains(&ReadOnly::Subpath(root.join(".git/modules")))
    );
    assert_three_states(&s);

    // A link there, dangling or not, is pinned; where it leads is protected by the same rule.
    for (target, exists) in [("../githooks", false), ("../githooks", true)] {
        let fx = Fx::new();
        let root = fx.plain_repo();
        fs::remove_dir(root.join(".git/hooks")).unwrap();
        if exists {
            fx.dir("proj/githooks");
        }
        symlink(target, root.join(".git/hooks")).unwrap();
        let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
        inputs.missing = vec![root.join(".git/hooks")];
        let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
        assert!(
            s.links_must_stay
                .contains(&link_text(&root.join(".git/hooks")))
        );
        assert!(!s.absent_must_stay.contains(&root.join(".git/hooks")));
        assert_eq!(s.absent_must_stay.contains(&root.join("githooks")), !exists);
        assert!(!s.writable(&root.join("githooks/pre-commit")));
        assert_three_states(&s);
    }
}

#[test]
fn pinned_links_survive_widening_and_withheld_writes() {
    // Outside the root, `~/.gitconfig`'s link is not listed until a widening reaches it.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let home = fx.home();
    symlink("dotfiles/gitconfig", home.join(".gitconfig")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_config_reads = vec![home.join(".gitconfig")];
    let mut s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    let pin = link_text(&home.join(".gitconfig"));
    assert!(!s.links_must_stay.contains(&pin));
    let w = Widen {
        read: vec![],
        write: vec![home.clone()],
        not_widened: vec![],
    };
    assert!(s.widen(&w, vec![]).is_empty());
    assert!(s.links_must_stay.contains(&pin));
    assert_three_states(&s);
    // The widening's own masks: a masked link is pinned too.
    symlink("later", home.join("masked")).unwrap();
    s.widen(
        &Widen {
            read: vec![],
            write: vec![],
            not_widened: vec![],
        },
        vec![home.join("masked")],
    );
    assert!(s.links_must_stay.contains(&link_text(&home.join("masked"))));

    // With writes withheld (an unreadable hooks path), the root's links are still listed.
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let root = fx.plain_repo();
    fs::remove_dir(root.join(".git/hooks")).unwrap();
    symlink("../.githooks", root.join(".git/hooks")).unwrap();
    let locked = fx.dir("proj/locked");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(locked.clone());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(s.writes_withheld());
    assert!(
        s.links_must_stay
            .contains(&link_text(&root.join(".git/hooks")))
    );
}

/// A lead scope rooted at home whose `~/.gitconfig` holds `cfg`.
fn lead_with_gitconfig(fx: &Fx, cfg: &[u8]) -> ScopePolicy {
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    let gitconfig = fx.p("home/.gitconfig");
    fs::write(&gitconfig, cfg).unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![gitconfig];
    ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed())
}

#[test]
fn lead_scope_reads_git_config_as_bytes_and_withholds_writes_when_it_cannot_read_one() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let home = fx.home();

    // A Latin-1 `user.name` before the include: git reads the file, and so does the builder.
    let s = lead_with_gitconfig(
        &fx,
        b"[user]\n\tname = Jos\xe9\n[include]\n\tpath = ~/.gitconfig.local\n",
    );
    assert!(!s.writes_withheld());
    assert!(!s.writable(&home.join(".gitconfig.local")));
    assert!(s.absent_must_stay.contains(&home.join(".gitconfig.local")));
    assert!(s.writable(&home.join("notes.txt")));

    // An include value that is not UTF-8 cannot be followed with certainty.
    let s = lead_with_gitconfig(&fx, b"[include]\n\tpath = ~/x\xe9.inc\n");
    assert!(s.writes_withheld());
    assert!(s.write.is_empty());

    // A config file, or an include, that exists but cannot be read.
    let s = lead_with_gitconfig(&fx, b"[include]\n\tpath = ~/locked.inc\n");
    assert!(!s.writes_withheld());
    let locked = fx.file("home/locked.inc");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let s = lead_with_gitconfig(&fx, b"[include]\n\tpath = ~/locked.inc\n");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(s.writes_withheld(), "an unreadable include was skipped");
    let gitconfig = fx.p("home/.gitconfig");
    fs::set_permissions(&gitconfig, fs::Permissions::from_mode(0o000)).unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![gitconfig.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    fs::set_permissions(&gitconfig, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        s.writes_withheld(),
        "an unreadable ~/.gitconfig was skipped"
    );
}

#[test]
fn git_config_the_builder_does_not_fully_understand_withholds_writes() {
    // Each of these is a file git rejects, or a value git would follow that the builder
    // cannot name with certainty. The builder never skips past one.
    let rejected: &[&[u8]] = &[
        b"[include\n\tpath = ~/a.inc\n",
        b"[include \"x]\n\tpath = ~/a.inc\n",
        b"[include x]\n\tpath = ~/a.inc\n",
        b"[include \"x\" ]\n\tpath = ~/a.inc\n",
        b"[inc;lude]\n\tpath = ~/a.inc\n",
        b"[]\n\tpath = ~/a.inc\n",
        b"[us\xe9r]\n\tname = a\n",
        b"[include]\n\tpath = \"~/a.inc\n",
        b"[user]\n\tname = a\\qb\n[include]\n\tpath = ~/a.inc\n",
        b"[include]\n\tpath\n",
        b"[include]\n\tpath.x = ~/a.inc\n",
        b"[include]\n\t9path = ~/a.inc\n",
        b"[core]\n\tbare # a comment git rejects\n",
        b"?junk\n[include]\n\tpath = ~/a.inc\n",
        b"\x0c[include]\n\tpath = ~/a.inc\n",
        // A trailing form feed is part of the value, as git reads it: a control character.
        b"[include]\n\tpath = ~/ff.inc\x0c\n",
        // An empty include value, and a newline inside a quoted subsection: git rejects both.
        b"[include]\n\tpath =\n",
        b"[include \"x\n\"]\n\tpath = ~/a.inc\n",
    ];
    for cfg in rejected {
        let fx = Fx::new();
        let s = lead_with_gitconfig(&fx, cfg);
        assert!(
            s.writes_withheld(),
            "{:?} was read past",
            String::from_utf8_lossy(cfg)
        );
        assert!(!s.writable(&fx.p("home/ff.inc")));
    }
    // Files git reads as written: the scope keeps its write roots.
    let accepted: &[&[u8]] = &[
        b"[core]\n\tbare\n\tbare = true ; c\n",
        b"; c\n# c\n\r\n[core] bare = true\n",
        b"[remote \"o\\\"x\"]\n\turl = u\n",
        b"[section.sub]\n\tk = v\n",
        b"[user]\n\tname = a\x0cb\n",
        b"[user]\n\tname = \"a\\tb\\n\"\n",
    ];
    for cfg in accepted {
        let fx = Fx::new();
        let s = lead_with_gitconfig(&fx, cfg);
        assert!(
            !s.writes_withheld(),
            "{:?} withheld writes",
            String::from_utf8_lossy(cfg)
        );
    }
}

#[test]
fn git_config_includes_past_gits_depth_limit_withhold_writes() {
    // Git reads ten levels of include and dies on an eleventh; the builder reads as far.
    let chain = |fx: &Fx, levels: usize| {
        for i in 1..=levels {
            let next = if i < levels {
                format!("[include]\n\tpath = ~/inc{}\n", i + 1)
            } else {
                "[user]\n\tname = u\n".to_string()
            };
            fs::write(fx.p(&format!("home/inc{i}")), next).unwrap();
        }
        lead_with_gitconfig(fx, b"[include]\n\tpath = ~/inc1\n")
    };
    let fx = Fx::new();
    let s = chain(&fx, 10);
    assert!(!s.writes_withheld());
    assert!(!s.writable(&fx.p("home/inc10")));
    let fx = Fx::new();
    let s = chain(&fx, 11);
    assert!(s.writes_withheld());
}

#[test]
fn lead_scope_protects_the_xdg_config_file_through_a_dangling_link() {
    // `$XDG_CONFIG_HOME/git/` exists; its `config` is a dangling link into the project root.
    let fx = Fx::new();
    let root = fx.dir("home/dotfiles");
    fx.dir("home/dotfiles/.git/hooks");
    fx.file("home/dotfiles/.git/HEAD");
    let xdg = fx.dir("home/.config/git");
    symlink("../../dotfiles/xdg-config", xdg.join("config")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_config_reads = vec![xdg];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&root.join("xdg-config")));
    assert!(s.absent_must_stay.contains(&root.join("xdg-config")));
    assert!(s.writable(&root.join("other")));
}

#[test]
fn lead_scope_protects_the_targets_of_links_inside_core_hooks_path() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let husky = fx.dir("proj/.husky");
    fx.file("proj/scripts/pre-commit");
    fx.file("proj/scripts/other.sh");
    symlink("../scripts/pre-commit", husky.join("pre-commit")).unwrap();
    symlink("../scripts/pre-push", husky.join("pre-push")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(husky.clone());
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&root.join("scripts/pre-commit")));
    assert!(!s.writable(&root.join("scripts/pre-push")));
    assert!(s.absent_must_stay.contains(&root.join("scripts/pre-push")));
    assert!(s.writable(&root.join("scripts/other.sh")));
    assert!(!s.writes_withheld());

    // A hooks path that cannot be listed hides its links.
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&husky, fs::Permissions::from_mode(0o000)).unwrap();
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    fs::set_permissions(&husky, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(s.writes_withheld());
}

#[test]
fn lead_scope_keeps_every_link_on_the_way_to_a_protected_entry() {
    // `core.hooksPath` through a link in the middle of a chain, and through a linked parent.
    let fx = Fx::new();
    let root = fx.plain_repo();
    fx.dir("proj/hooks-real");
    symlink("hooks-mid", root.join(".husky")).unwrap();
    symlink("hooks-real", root.join("hooks-mid")).unwrap();
    fx.dir("proj/tools/hooks");
    symlink("tools", root.join("alias")).unwrap();
    // A hook linked through a link, and `~/.gitconfig` through one.
    fx.file("proj/scripts/real.sh");
    symlink("real.sh", root.join("scripts/current")).unwrap();
    symlink("../../scripts/current", root.join(".git/hooks/pre-commit")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.hooks_path = Some(root.join(".husky"));
    inputs.git_targets = vec![root.join("alias/hooks")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    for hop in ["hooks-mid", ".husky", "alias", "scripts/current"] {
        let hop = root.join(hop);
        assert!(!s.writable(&hop), "{hop:?} can be repointed");
        assert!(
            s.read_only.contains(&ReadOnly::Literal(hop.clone())),
            "{hop:?}"
        );
    }
    assert!(!s.writable(&root.join("hooks-real/pre-commit")));
    assert!(!s.writable(&root.join("tools/hooks/pre-commit")));
    assert!(!s.writable(&root.join("scripts/real.sh")));
    assert!(s.writable(&root.join("src/a.rs")));
    assert_canonical(&s);
}

#[test]
fn absent_fixed_denies_and_masks_under_a_write_root_must_stay_absent() {
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    // A mask whose target is not there yet, and `~/.aws` through a link loop.
    symlink("secret.txt", home.join("masked-link")).unwrap();
    symlink("aws-b", home.join(".aws")).unwrap();
    symlink(".aws", home.join("aws-b")).unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.masks = vec![home.join("masked-link")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    for p in [".ssh", ".claude", "secret.txt"] {
        assert!(
            s.absent_must_stay.contains(&home.join(p)),
            "{p} not in absent_must_stay"
        );
    }
    // The loop exists: its links are pinned instead.
    for l in [".aws", "aws-b", "masked-link"] {
        assert!(s.links_must_stay.contains(&link_text(&home.join(l))), "{l}");
    }
    assert!(!s.writes_withheld());

    // Outside the root they are not listed, until a widening puts a root above them.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let mut s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    assert!(!s.absent_must_stay.contains(&fx.p("home/.ssh")));
    let w = Widen {
        read: vec![],
        write: vec![fx.home()],
        not_widened: vec![],
    };
    // The widening's own masks too: here one whose target is not there yet.
    symlink("masked-later", fx.p("home/masked-link")).unwrap();
    assert!(s.widen(&w, vec![fx.p("home/masked-link")]).is_empty());
    assert!(s.absent_must_stay.contains(&fx.p("home/.ssh")));
    assert!(s.absent_must_stay.contains(&fx.p("home/.claude")));
    assert!(s.absent_must_stay.contains(&fx.p("home/masked-later")));
}

#[test]
fn lead_scope_withholds_writes_when_a_protected_path_cannot_be_looked_at() {
    use std::os::unix::fs::PermissionsExt;
    // The hooks path lies in a directory the builder cannot search: a link there is unknown.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let locked = fx.dir("proj/locked/hooks");
    let locked = locked.parent().unwrap().to_path_buf();
    fx.file("proj/locked/fsmon.sh");
    let hooks = {
        let mut i = fx.lead_inputs(&root, Some(plain_git(&root)));
        i.hooks_path = Some(locked.join("hooks"));
        i
    };
    // A program target there: the builder cannot tell whether it is a link.
    let target = {
        let mut i = fx.lead_inputs(&root, Some(plain_git(&root)));
        i.git_targets = vec![locked.join("fsmon.sh")];
        i
    };
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let built =
        [hooks, target].map(|i| ScopePolicy::lead(&i, &fx.shared(&settings()), &fx.fixed()));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    for s in built {
        assert!(s.writes_withheld());
        assert!(s.write.is_empty());
    }
}

#[test]
fn lead_scope_expands_a_non_utf8_tilde_input_against_home() {
    use std::ffi::OsString;
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    let name = OsString::from_vec(b"h\xff".to_vec());
    let hooks = home.join(&name);
    // APFS refuses a name that is not UTF-8; the entry is then absent, and cannot be looked
    // at, so the scope withholds writes.
    let made = fs::create_dir(&hooks).is_ok();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    let mut text = b"~/".to_vec();
    text.extend_from_slice(b"h\xff");
    inputs.hooks_path = Some(PathBuf::from(OsString::from_vec(text)));
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    // Read as relative, it would have protected `<home>/~/h\xff` instead.
    assert!(s.writes_withheld() || !s.writable(&hooks.join("pre-commit")));
    if made {
        assert!(!s.writes_withheld());
        assert!(s.writable(&home.join("notes.txt")));
    }
}

#[test]
fn run_dir_scope_protects_its_git_entry_through_links_and_never_widens_unresolved() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let shared = fx.shared(&settings());
    // `work/.git` is a dangling link into the task directory.
    let git = task.join("work/.git");
    fs::remove_dir_all(&git).unwrap();
    symlink("../git-real", &git).unwrap();
    let s = ScopePolicy::sidekick(&task, &objects, &shared, vec![], &fx.fixed());
    assert!(!s.writable(&task.join("git-real/hooks/pre-commit")));
    assert!(s.absent_must_stay.contains(&task.join("git-real")));
    assert!(!s.writes_withheld());

    // A loop: writes withheld.
    fs::remove_file(&git).unwrap();
    symlink("loop-b", &git).unwrap();
    symlink(".git", task.join("work/loop-b")).unwrap();
    let s = ScopePolicy::sidekick(&task, &objects, &shared, vec![], &fx.fixed());
    assert!(s.writes_withheld());
    assert!(s.write.is_empty());

    // A task directory that cannot be resolved: no write roots, and widening grants none.
    let fx = Fx::new();
    let (_, objects) = fx.task();
    let tasks = fx.tasks();
    symlink("t9b", tasks.join("s1/t9")).unwrap();
    symlink("t9", tasks.join("s1/t9b")).unwrap();
    let out = fx.dir("out");
    let mut s = ScopePolicy::sidekick(
        &tasks.join("s1/t9"),
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    assert!(s.writes_withheld());
    let w = Widen {
        read: vec![],
        write: vec![out.clone()],
        not_widened: vec![],
    };
    assert_eq!(s.widen(&w, vec![]), vec![out.clone()]);
    assert!(!s.writable(&out.join("x")));
}

/// One protected entry, for the invariant table below.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    GitHooks,
    HookLink,
    GitConfig,
    HooksPath,
    HooksPathLink,
    NestedGit,
    GitTarget,
    ConfigRead,
    Include,
    XdgConfig,
    Missing,
    Mask,
    FixedDeny,
    ClaudeDir,
    Takeover,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Absent,
    File,
    Dir,
    DanglingIn,
    DanglingOut,
    LinkIn,
    LinkOut,
    Loop,
    Chain,
}

impl Kind {
    const ALL: [Kind; 15] = [
        Kind::GitHooks,
        Kind::HookLink,
        Kind::GitConfig,
        Kind::HooksPath,
        Kind::HooksPathLink,
        Kind::NestedGit,
        Kind::GitTarget,
        Kind::ConfigRead,
        Kind::Include,
        Kind::XdgConfig,
        Kind::Missing,
        Kind::Mask,
        Kind::FixedDeny,
        Kind::ClaudeDir,
        Kind::Takeover,
    ];

    /// Where the entry lies, under the lead's root (home) or the takeover root.
    fn path(self, fx: &Fx) -> PathBuf {
        fx.p(match self {
            Kind::GitHooks => "home/.git/hooks",
            Kind::HookLink => "home/.git/hooks/pre-commit",
            Kind::GitConfig => "home/.git/config",
            Kind::HooksPath => "home/.husky",
            Kind::HooksPathLink => "home/.husky/pre-commit",
            Kind::NestedGit => "home/vendor/x/.git",
            Kind::GitTarget => "home/fsmon.sh",
            Kind::ConfigRead => "home/.gitconfig",
            Kind::Include => "home/inc.cfg",
            Kind::XdgConfig => "home/.config/git/config",
            Kind::Missing => "home/.git/modules",
            Kind::Mask => "home/secret.key",
            Kind::FixedDeny => "home/.ssh",
            Kind::ClaudeDir => "home/.claude",
            Kind::Takeover => "tk/.git",
        })
    }

    fn is_dir(self) -> bool {
        matches!(
            self,
            Kind::GitHooks
                | Kind::HooksPath
                | Kind::NestedGit
                | Kind::Missing
                | Kind::FixedDeny
                | Kind::ClaudeDir
                | Kind::Takeover
        )
    }
}

/// Puts the entry at `p` in `state`. Returns where it finally leads (when a link) and the
/// links on the way.
fn make_entry(fx: &Fx, p: &Path, state: State, dir: bool) -> (Option<PathBuf>, Vec<PathBuf>) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    let real = |rel: &str| {
        let t = fx.p(rel);
        if dir {
            fs::create_dir_all(&t).unwrap();
        } else {
            fs::create_dir_all(t.parent().unwrap()).unwrap();
            fs::write(&t, "").unwrap();
        }
        t
    };
    match state {
        State::Absent => (None, vec![]),
        State::File => {
            fs::write(p, "").unwrap();
            (None, vec![])
        }
        State::Dir => {
            fs::create_dir_all(p).unwrap();
            (None, vec![])
        }
        State::DanglingIn | State::DanglingOut => {
            let t = fx.p(if state == State::DanglingIn {
                "home/tgt"
            } else {
                "out/tgt"
            });
            symlink(&t, p).unwrap();
            (Some(t), vec![p.to_path_buf()])
        }
        State::LinkIn | State::LinkOut => {
            let t = real(if state == State::LinkIn {
                "home/real"
            } else {
                "out/real"
            });
            symlink(&t, p).unwrap();
            (Some(t), vec![p.to_path_buf()])
        }
        State::Loop => {
            symlink(fx.p("home/loop-b"), p).unwrap();
            symlink(p, fx.p("home/loop-b")).unwrap();
            (None, vec![p.to_path_buf()])
        }
        State::Chain => {
            let t = real("home/real");
            let mid = fx.p("home/mid");
            symlink(&t, &mid).unwrap();
            symlink(&mid, p).unwrap();
            (Some(t), vec![p.to_path_buf(), mid])
        }
    }
}

/// Every protected entry that a write root reaches, and every link on the way to it, is in
/// one of three states, by `lstat` (the round-4 ruling): absent and in `absent_must_stay`
/// (or held inside an existing bound directory); a link, in `links_must_stay` with its
/// current text and never counted as bound; or anything else that exists, bound read-only
/// (or denied) by an entry that is not itself a link. Otherwise the scope's writes are
/// withheld.
fn assert_invariant(
    s: &ScopePolicy,
    kind: Kind,
    state: State,
    p: &Path,
    target: &Option<PathBuf>,
    hops: &[PathBuf],
    when: &str,
) {
    let cell = format!("{kind:?} x {state:?} ({when})");
    if s.writes_withheld() {
        assert!(s.write.is_empty(), "{cell}");
        return;
    }
    assert_three_states(s);
    let is_link = |x: &Path| fs::symlink_metadata(x).is_ok_and(|m| m.file_type().is_symlink());
    // A real bind: the bound path exists and is not a link.
    let real = |r: &Path| fs::symlink_metadata(r).is_ok() && !is_link(r);
    let reached = |x: &Path| s.write.iter().any(|w| x.starts_with(w));
    let bound = |x: &Path| {
        s.read_only.iter().any(|r| match r {
            ReadOnly::Subpath(r) => x.starts_with(r) && real(r),
            ReadOnly::Literal(r) | ReadOnly::GitEntry(r) => r == x && real(r),
        }) || s
            .masks
            .iter()
            .chain(&s.fixed_denies)
            .any(|d| x.starts_with(d) && real(d))
    };
    let pinned = |x: &Path| {
        fs::read_link(x).is_ok_and(|t| s.links_must_stay.contains(&(x.to_path_buf(), t)))
    };
    for x in std::iter::once(p.to_path_buf())
        .chain(target.clone())
        .chain(hops.iter().cloned())
    {
        if !reached(&x) {
            continue;
        }
        if is_link(&x) {
            assert!(pinned(&x), "{cell}: link {x:?} not pinned with its text");
            assert!(!s.writable(&x), "{cell}: link {x:?} writable");
            continue;
        }
        assert!(!s.writable(&x), "{cell}: {x:?} writable");
        if fs::symlink_metadata(&x).is_ok() {
            assert!(bound(&x), "{cell}: {x:?} exists but is not bound");
        } else {
            // An absent path inside an existing read-only directory is held by that bind.
            let held = s.read_only.iter().any(|r| match r {
                ReadOnly::Subpath(r) => r != &x && x.starts_with(r) && real(r),
                _ => false,
            });
            assert!(
                held || s.absent_must_stay.contains(&x),
                "{cell}: {x:?} absent but not listed"
            );
        }
        if kind.is_dir() {
            assert!(
                !s.writable(&x.join("pre-commit")),
                "{cell}: {x:?}/pre-commit writable"
            );
        }
    }
}

#[test]
fn every_protected_entry_is_bound_listed_or_withholds_writes() {
    let states = [
        State::Absent,
        State::File,
        State::Dir,
        State::DanglingIn,
        State::DanglingOut,
        State::LinkIn,
        State::LinkOut,
        State::Loop,
        State::Chain,
    ];
    for kind in Kind::ALL {
        for state in states {
            let fx = Fx::new();
            let home = fx.home();
            fx.dir("out");
            fx.dir("tk");
            fx.file("home/.git/HEAD");
            if !matches!(kind, Kind::GitHooks | Kind::HookLink) {
                fx.dir("home/.git/hooks");
            }
            if kind == Kind::HookLink {
                fx.dir("home/.git/hooks");
            }
            if kind == Kind::HooksPathLink {
                fx.dir("home/.husky");
            }
            if kind == Kind::XdgConfig {
                fx.dir("home/.config/git");
            }
            let p = kind.path(&fx);
            let (target, hops) = make_entry(&fx, &p, state, kind.is_dir());
            let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
            match kind {
                Kind::HooksPath => inputs.hooks_path = Some(p.clone()),
                Kind::HooksPathLink => inputs.hooks_path = Some(home.join(".husky")),
                Kind::NestedGit => inputs.nested_git = vec![p.clone()],
                Kind::GitTarget => inputs.git_targets = vec![p.clone()],
                Kind::ConfigRead => inputs.git_config_reads = vec![p.clone()],
                Kind::Include => {
                    fs::write(fx.p("home/.gitconfig"), "[include]\n\tpath = ~/inc.cfg\n").unwrap();
                    inputs.git_config_reads = vec![fx.p("home/.gitconfig")];
                }
                Kind::XdgConfig => inputs.git_config_reads = vec![fx.p("home/.config/git")],
                Kind::Missing => inputs.missing = vec![p.clone()],
                Kind::Mask => inputs.masks = vec![p.clone()],
                Kind::Takeover => inputs.write_roots = vec![fx.p("tk")],
                _ => {}
            }
            let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
            assert_invariant(&s, kind, state, &p, &target, &hops, "built");
            // A widening above every entry never lifts one.
            let mut wide = s.clone();
            let w = Widen {
                read: vec![],
                write: vec![fx.base.clone()],
                not_widened: vec![],
            };
            let refused = wide.widen(&w, vec![]);
            assert_eq!(
                refused.is_empty(),
                !s.writes_withheld(),
                "{kind:?} x {state:?}"
            );
            assert_invariant(&wide, kind, state, &p, &target, &hops, "widened");
        }
    }
}

#[test]
fn widening_never_lifts_a_read_only_entry() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let out = fx.dir("out");
    let mut s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    let git = task.join("work/.git");
    let w = Widen {
        read: vec![fx.p("home/.ssh/id_rsa")],
        write: vec![
            git.join("hooks"),
            git.clone(),
            task.join("work"),
            out.clone(),
        ],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![]);
    assert!(s.writable(&out.join("x")));
    assert!(!s.writable(&git.join("hooks/pre-commit")));
    assert!(!s.writable(&git.join("config")));
    assert!(!s.writable(&task.join("work")));
    assert!(!s.readable(&fx.p("home/.ssh/id_rsa")));
    for p in [
        git.join("hooks"),
        git.clone(),
        task.join("work"),
        fx.p("home/.ssh/id_rsa"),
    ] {
        assert!(refused.contains(&p), "{p:?} not reported as refused");
    }
    assert!(!refused.contains(&out));

    // The lead's own git entries too.
    let root = fx.plain_repo();
    let mut s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    let w = Widen {
        read: vec![],
        write: vec![
            root.join(".git/hooks/sub"),
            root.join(".git/config"),
            root.join(".git"),
        ],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![]);
    assert_eq!(refused.len(), 3);
    assert!(!s.writable(&root.join(".git/hooks/sub/x")));
    assert!(!s.writable(&root.join(".git/config")));
    assert!(!s.writable(&root.join(".git")));

    // A path approved as a link's own form that now resolves elsewhere (repointed in
    // between) is not widened.
    let real = fx.dir("repointed");
    let link = fx.p("approved");
    symlink(&real, &link).unwrap();
    let w = Widen {
        read: vec![link.clone()],
        write: vec![link.clone()],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![]);
    assert_eq!(refused, vec![link.clone(), link]);
    assert!(!s.readable(&real.join("x")) && !s.writable(&real.join("x")));
}

#[test]
fn lead_scope_reads_git_user_config_through_links_and_includes() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let real = fx.p("home/dotfiles/gitconfig");
    fx.dir("home/dotfiles");
    fs::write(
        &real,
        "[user]\n\tname = U\n[include]\n\tpath = inc\n[includeIf \"gitdir:~/w/\"]\n\tpath = \"~/work.inc\"\n\
         [include]\n\tpath = ~/.fusor/settings.json\n\tpath = ~/.ssh/config\n",
    )
    .unwrap();
    let fusor_settings = fx.file("home/.fusor/settings.json");
    let ssh = fx.file("home/.ssh/config");
    let inc = fx.file("home/dotfiles/inc");
    let work = fx.file("home/work.inc");
    fx.file("home/dotfiles/other");
    symlink(&real, fx.p("home/.gitconfig")).unwrap();
    let xdg = fx.dir("home/.config/git");
    fx.file("home/.config/git/ignore");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.git_config_reads = vec![fx.p("home/.gitconfig"), xdg.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(s.readable(&real));
    assert!(s.readable(&inc));
    assert!(s.readable(&work));
    assert!(s.readable(&xdg.join("ignore")));
    assert!(!s.readable(&fx.p("home/dotfiles/other")));
    // An include into a fixed deny never opens it.
    assert!(!s.readable(&fusor_settings) && !s.readable(&ssh));
    for p in [&real, &inc, &work] {
        assert!(!s.writable(p));
    }
    assert_canonical(&s);
}

#[test]
fn git_config_include_values_are_read_as_git_reads_them() {
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    let gitconfig = fx.p("home/.gitconfig");
    fs::write(
        &gitconfig,
        "# path = ~/commented.inc\n\
         [user]\n\tpath = ~/user.inc\n\
         [include]\n\tpath = ~/.gitconfig.work  # work identity\n\
         \tpath = \"~/semi;colon.inc\" ; quoted\n\
         \tpath = ~/cont\\\n.inc\n\
         [include] path = ~/same-line.inc\n\
         [includeIf \"gitdir:~/a/\"]\n\tPath = ~/esc\\\\aped.inc\t\n",
    )
    .unwrap();
    let targets = [
        ".gitconfig.work",
        "semi;colon.inc",
        "cont.inc",
        "same-line.inc",
        "esc\\aped.inc",
    ]
    .map(|n| fx.file(&format!("home/{n}")));
    let commented = fx.file("home/commented.inc");
    let user = fx.file("home/user.inc");
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![gitconfig.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&gitconfig));
    for t in &targets {
        assert!(!s.writable(t), "{t:?} writable");
        assert!(s.readable(t));
    }
    for p in [&commented, &user] {
        assert!(s.writable(p), "{p:?} read as an include");
    }

    // Git skips a UTF-8 byte order mark at the start of a file.
    let bom = fx.p("home/bom.gitconfig");
    fs::write(&bom, "\u{feff}[include]\n\tpath = ~/bom.inc\n").unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![bom];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writable(&home.join("bom.inc")));
    assert!(s.writable(&home.join("notes.txt")));

    // Git 2.54 keeps unquoted whitespace inside a value as the character itself: the target
    // holds a tab, which no path list carries, so the scope gets no write roots (rather
    // than protecting `a b.inc`, which git never reads).
    let tab = fx.p("home/tab.gitconfig");
    fs::write(&tab, "[include]\n\tpath = ~/a\tb.inc\n").unwrap();
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![tab];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(s.writes_withheld());
    assert!(!s.writable(&home.join("a\tb.inc")));
}

#[test]
fn shared_reads_use_narrowed_toolchain_roots() {
    let fx = Fx::new();
    for d in [
        ".cargo/registry",
        ".cargo/git",
        ".cargo/bin",
        ".rustup/toolchains/stable",
        ".npm",
    ] {
        fx.dir(&format!("home/{d}"));
    }
    fx.file("home/.cargo/config.toml");
    fx.file("home/.cargo/credentials.toml");
    fx.file("home/.rustup/settings.toml");
    let planted = fx.file("home/.cargo/registry/.npmrc");
    let extra = fx.dir("extra");
    fx.file("home/.ssh/id_rsa");
    let settings = SandboxSettings {
        read_paths: vec![extra.clone(), fx.p("missing"), fx.p("home/.ssh")],
        ..SandboxSettings::default()
    };
    let shared = fx.shared(&settings);
    assert!(shared.toolchain.contains(&fx.p("home/.cargo/registry")));
    assert!(shared.toolchain.contains(&fx.p("home/.rustup/toolchains")));
    assert!(!shared.toolchain.contains(&fx.p("home/.cargo")));
    assert!(!shared.toolchain.contains(&fx.p("home/.rustup")));
    // Missing toolchain roots and read paths are left out.
    assert!(!shared.toolchain.contains(&fx.p("home/.cache/pip")));
    assert!(!shared.read_paths.contains(&fx.p("missing")));
    assert!(shared.toolchain_denies.contains(&planted));

    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(&task, &objects, &shared, vec![], &fx.fixed());
    assert!(s.readable(&fx.p("home/.cargo/registry/x")));
    assert!(s.readable(&fx.p("home/.rustup/toolchains/stable/bin/rustc")));
    assert!(!s.readable(&fx.p("home/.cargo/config.toml")));
    assert!(!s.readable(&fx.p("home/.cargo/credentials.toml")));
    assert!(!s.readable(&fx.p("home/.rustup/settings.toml")));
    assert!(!s.readable(&planted));
    assert!(s.readable(&extra.join("x")));
    // A read path inside a home secret never opens it.
    assert!(!s.read.contains(&fx.p("home/.ssh")));
    assert!(!s.readable(&fx.p("home/.ssh/id_rsa")));
}

#[test]
fn a_toolchain_root_resolving_into_a_home_secret_is_not_read() {
    let fx = Fx::new();
    let key = fx.file("home/.gnupg/private-keys-v1.d/k.key");
    symlink(fx.p("home/.gnupg/private-keys-v1.d"), fx.p("home/.npm")).unwrap();
    fx.dir("home/.cargo/registry");
    let shared = fx.shared(&settings());
    let root = fx.plain_repo();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &shared,
        &fx.fixed(),
    );
    assert!(!s.readable(&key));
    assert!(s.readable(&fx.p("home/.cargo/registry/x")));
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(&task, &objects, &shared, vec![], &fx.fixed());
    assert!(!s.readable(&key));
    assert!(s.readable(&fx.p("home/.cargo/registry/x")));
}

#[test]
fn lead_scope_masks_env_files_in_the_project_root() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let env = fx.file("proj/.env");
    let local = fx.file("proj/sub/.env.local");
    let example = fx.file("proj/.env.example");
    let pem = fx.file("proj/tls/test.pem");
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.masks = vec![env.clone(), local.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(s.masks.contains(&env) && s.masks.contains(&local));
    assert!(!s.masks.contains(&example) && !s.masks.contains(&pem));
    for p in [&env, &local] {
        assert!(!s.readable(p) && !s.writable(p));
    }
    assert!(s.readable(&example) && s.readable(&pem));
    assert!(s.ancestors.contains(&root.join("sub")));
    assert!(!s.writable(&root.join("sub")));
    // A `.env` file created later is covered by the root's name rule.
    assert!(s.mask_roots.contains(&root));
    assert!(!s.readable(&root.join("later/.env.production")));
    assert!(!s.readable(&root.join("later/.env/x")));
    assert!(s.readable(&root.join("later/.env.sample")));
}

#[test]
fn lead_scope_under_home_masks_home_secrets() {
    let fx = Fx::new();
    let home = fx.home();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    let key = fx.file("home/.ssh/id_rsa");
    let fusor_settings = fx.file("home/.fusor/settings.json");
    let claude = fx.file("home/.claude/settings.json");
    let gitconfig = fx.file("home/.gitconfig");
    fx.file("home/.config/gcloud/credentials.db");
    let mut inputs = fx.lead_inputs(&home, Some(plain_git(&home)));
    inputs.git_config_reads = vec![gitconfig.clone()];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(s.fixed_denies.contains(&home.join(".ssh")));
    assert!(s.fixed_denies.contains(&home.join(".fusor")));
    assert!(!s.readable(&key) && !s.writable(&key));
    assert!(!s.writable(&fusor_settings) && !s.readable(&fusor_settings));
    assert!(!s.readable(&fx.p("home/.config/gcloud/credentials.db")));
    assert!(s.readable(&claude) && !s.writable(&claude));
    assert!(s.readable(&gitconfig) && !s.writable(&gitconfig));
    assert!(s.ancestors.contains(&home.join(".config")));
    assert!(s.writable(&home.join("notes.txt")));
}

#[test]
fn masks_apply_under_every_root() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let extra_env = fx.file("extra/.env");
    let npmrc = fx.file("wide/.npmrc");
    fx.file("wide/a");
    let settings = SandboxSettings {
        read_paths: vec![fx.p("extra")],
        ..SandboxSettings::default()
    };
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.masks = vec![extra_env.clone()];
    let mut s = ScopePolicy::lead(&inputs, &fx.shared(&settings), &fx.fixed());
    assert!(s.masks.contains(&extra_env));
    assert!(s.readable(&fx.p("extra/b")));
    assert!(!s.readable(&extra_env));
    assert!(s.mask_roots.contains(&fx.p("extra")));

    let w = Widen {
        read: vec![fx.p("wide")],
        write: vec![],
        not_widened: vec![],
    };
    let refused = s.widen(&w, vec![npmrc.clone()]);
    assert!(refused.is_empty());
    assert!(s.readable(&fx.p("wide/a")));
    assert!(s.masks.contains(&npmrc));
    assert!(!s.readable(&npmrc));
    assert!(s.mask_roots.contains(&fx.p("wide")));
    assert!(!s.readable(&fx.p("wide/.env.local")));
}

fn env_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn real_homes() -> RealHomes {
    RealHomes {
        cargo_home: Some("/real/cargo".into()),
        rustup_home: Some("/real/rustup".into()),
        gopath: Some("/real/go".into()),
    }
}

#[test]
fn sandbox_env_is_an_allowlist() {
    let fx = Fx::new();
    let root = fx.plain_repo();
    let mut s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    s.network = Some(ProxyEndpoint::Tcp {
        addr: "127.0.0.1:4567".parse().unwrap(),
        token: "tok".into(),
    });
    let env = env_of(&[
        ("PATH", "/usr/bin"),
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C"),
        ("TERM", "xterm"),
        ("TZ", "UTC"),
        ("USER", "u"),
        ("LOGNAME", "u"),
        ("HOME", "/home/u"),
        ("TMPDIR", "/t"),
        ("AWS_REGION", "us-east-1"),
        ("MY_TOKEN", "abcdefgh12345"),
        ("FOO", "bar"),
        ("NO_PROXY", "*"),
        ("https_proxy", "http://evil:1"),
        ("CARGO_HOME", "/wrong"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "safe.bareRepository"),
        ("GIT_CONFIG_VALUE_0", "explicit"),
    ]);
    let out = sandbox_env(&env, &s, None, &settings(), &real_homes());
    for k in [
        "PATH", "LANG", "LC_ALL", "TERM", "TZ", "USER", "LOGNAME", "TMPDIR",
    ] {
        assert_eq!(out.get(k), env.get(k), "{k}");
    }
    for k in ["AWS_REGION", "MY_TOKEN", "FOO", "NO_PROXY"] {
        assert!(!out.contains_key(k), "{k} kept");
    }
    // The lead keeps its own HOME.
    assert_eq!(out["HOME"], "/home/u");
    assert_eq!(out["CARGO_HOME"], "/real/cargo");
    assert_eq!(out["RUSTUP_HOME"], "/real/rustup");
    assert_eq!(out["GOPATH"], "/real/go");
    for k in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY", "https_proxy"] {
        assert_eq!(out[k], "http://tok@127.0.0.1:4567", "{k}");
    }
    // The git guard child_env adds survives.
    assert_eq!(out["GIT_CONFIG_KEY_0"], "safe.bareRepository");
    assert_eq!(out["GIT_CONFIG_VALUE_0"], "explicit");
    assert_eq!(out["GIT_CONFIG_COUNT"], "1");
    assert_eq!(out["GIT_TERMINAL_PROMPT"], "0");

    let with = SandboxSettings {
        env: vec![
            "AWS_REGION".into(),
            "MY_TOKEN".into(),
            "HTTPS_PROXY".into(),
            "ABSENT".into(),
        ],
        ..SandboxSettings::default()
    };
    let env2 = {
        let mut e = env.clone();
        e.insert("HTTPS_PROXY".into(), "http://evil:2".into());
        e
    };
    let out = sandbox_env(&env2, &s, None, &with, &real_homes());
    assert_eq!(out["AWS_REGION"], "us-east-1");
    assert!(!out.contains_key("MY_TOKEN"), "secret-named kept");
    assert!(!out.contains_key("ABSENT"));
    assert_eq!(out["HTTPS_PROXY"], "http://tok@127.0.0.1:4567");

    // No proxy: no proxy variables at all, even one `sandbox.env` names.
    s.network = None;
    for st in [settings(), with] {
        let out = sandbox_env(&env2, &s, None, &st, &real_homes());
        for k in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
        ] {
            assert!(!out.contains_key(k), "{k} kept");
        }
    }
}

#[test]
fn sandbox_env_points_home_into_the_run_dir_for_sidekicks() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let mut s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    s.network = Some(ProxyEndpoint::Unix(fx.p("proxy.sock")));
    let env = env_of(&[
        ("HOME", "/home/u"),
        ("PATH", "/usr/bin"),
        ("FUSOR_TASK", "s/t3"),
    ]);
    let out = sandbox_env(&env, &s, Some(&task), &settings(), &real_homes());
    let t = task.to_string_lossy();
    assert_eq!(out["HOME"], format!("{t}/home"));
    assert_eq!(out["GOMODCACHE"], format!("{t}/cache/go-mod"));
    assert_eq!(out["GOCACHE"], format!("{t}/cache/go-build"));
    assert_eq!(out["FUSOR_TASK"], "s/t3");
    assert_eq!(out["HTTPS_PROXY"], "http://127.0.0.1:3128");
    assert_eq!(out["CARGO_HOME"], "/real/cargo");

    // A sidekick without a run directory gets no HOME rather than the user's.
    let out = sandbox_env(&env, &s, None, &settings(), &real_homes());
    assert!(!out.contains_key("HOME"));

    // The lead keeps its HOME and gets no Go caches.
    let root = fx.plain_repo();
    let l = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    let out = sandbox_env(&env, &l, None, &settings(), &real_homes());
    assert_eq!(out["HOME"], "/home/u");
    assert!(!out.contains_key("GOMODCACHE") && !out.contains_key("GOCACHE"));
}

fn op(path: &str, access: Access, literal: bool) -> Operand {
    Operand {
        path: PathBuf::from(path),
        access,
        literal,
    }
}

#[test]
fn widen_names_outside_paths_by_access() {
    // `cp <tmp>/in out.txt`, with <tmp> outside the scope, as path_operands reads it.
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    let input = fx.file("tmpx/in");
    let tool = fx.file("tools/run.sh");
    let cwd = task.join("work");
    let ops = [
        op(&input.to_string_lossy(), Access::Read, true),
        op("out.txt", Access::Write, true),
        op(&tool.to_string_lossy(), Access::Exec, true),
        op(&fx.p("dest/new.txt").to_string_lossy(), Access::Write, true),
    ];
    let w = widen_operands(&ops, std::slice::from_ref(&cwd), &cwd, &s);
    assert_eq!(w.read, vec![input, tool]);
    assert_eq!(w.write, vec![fx.p("dest/new.txt")]);
    assert!(w.not_widened.is_empty());
}

#[test]
fn widen_canonicalises_the_longest_existing_ancestor() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    let cwd = task.join("work");
    // A link into the scope is inside it.
    symlink(task.join("work"), fx.p("into")).unwrap();
    let real = fx.dir("real");
    symlink(&real, fx.p("alias")).unwrap();
    let ops = [
        op(
            &fx.p("into/src/new.rs").to_string_lossy(),
            Access::Write,
            true,
        ),
        op(
            &fx.p("alias/new/out").to_string_lossy(),
            Access::Write,
            true,
        ),
    ];
    let w = widen_operands(&ops, std::slice::from_ref(&cwd), &cwd, &s);
    assert_eq!(w.write, vec![real.join("new/out")]);
    assert!(w.read.is_empty() && w.not_widened.is_empty());

    if cfg!(target_os = "macos") {
        let name = format!("/tmp/fusor-widen-{}-absent/out", std::process::id());
        let w = widen_operands(
            &[op(&name, Access::Write, true)],
            std::slice::from_ref(&cwd),
            &cwd,
            &s,
        );
        assert_eq!(w.write, vec![PathBuf::from(format!("/private{name}"))]);
    }
}

#[test]
fn widen_refuses_control_characters() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    let cwd = task.join("work");
    let nul = PathBuf::from(std::ffi::OsString::from_vec(b"/x/a\0b".to_vec()));
    let ops = [
        op("/x/a\nb", Access::Read, true),
        op("/x/a\x1bb", Access::Write, true),
        Operand {
            path: nul,
            access: Access::Read,
            literal: true,
        },
    ];
    let w = widen_operands(&ops, std::slice::from_ref(&cwd), &cwd, &s);
    assert!(w.read.is_empty() && w.write.is_empty());
    assert_eq!(w.not_widened.len(), 3);
    assert!(
        w.not_widened
            .iter()
            .all(|n| n.reason == NotWidenedReason::ControlCharacter)
    );
}

#[test]
fn run_time_operand_and_outside_cwd_are_not_widened() {
    let fx = Fx::new();
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    let cwd = task.join("work");
    let outside = fx.file("outside/a");
    // `cat /outside/a $X`
    let ops = [
        op(&outside.to_string_lossy(), Access::Read, true),
        op("$X", Access::Read, false),
    ];
    let w = widen_operands(&ops, std::slice::from_ref(&cwd), &cwd, &s);
    assert_eq!(w.read, vec![outside.clone()]);
    assert_eq!(w.not_widened.len(), 1);
    assert_eq!(w.not_widened[0].operand, "$X");
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::RunTime);

    // `cd /x && make`: the working directory is never widened.
    let x = fx.dir("x");
    let w = widen_operands(&[], std::slice::from_ref(&x), &cwd, &s);
    assert!(w.read.is_empty() && w.write.is_empty());
    assert_eq!(w.not_widened.len(), 1);
    assert_eq!(w.not_widened[0].operand, x.to_string_lossy());
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::OutsideCwd);

    // A path the scope protects is named, not widened.
    let w = widen_operands(
        &[op(
            &task.join("work/.git/hooks/x").to_string_lossy(),
            Access::Write,
            true,
        )],
        std::slice::from_ref(&cwd),
        &cwd,
        &s,
    );
    assert!(w.write.is_empty());
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::Protected);
}

/// A sidekick scope over `fx.task()`, with its working directory `work/`.
fn sidekick_scope(fx: &Fx) -> (ScopePolicy, PathBuf) {
    let (task, objects) = fx.task();
    let s = ScopePolicy::sidekick(
        &task,
        &objects,
        &fx.shared(&settings()),
        vec![],
        &fx.fixed(),
    );
    (s, task.join("work"))
}

#[test]
fn widen_for_names_outside_paths_by_access() {
    let fx = Fx::new();
    let (s, cwd) = sidekick_scope(&fx);
    let home = fx.home();
    let input = fx.file("tmpx/in");
    let read = fx.file("tmpx/r");
    let tool = fx.file("tools/run.sh");
    let dest = fx.p("dest/new.txt");
    fx.file("work-src/x");

    // `cp <tmp>/in out.txt`: a copy's source is a write operand as `evaluate` reads it, so
    // it is widened as one (Task 20b's ruling); the target inside the scope widens nothing.
    let w = widen_for(&format!("cp {} out.txt", input.display()), &cwd, &home, &s);
    assert_eq!(w.write, vec![input.clone()]);
    assert!(w.read.is_empty(), "{w:?}");
    assert!(w.not_widened.is_empty(), "{w:?}");

    // A read, a program run (widened as a read, never a write) and a redirect's target.
    let w = widen_for(
        &format!(
            "cat {} > {} && {}",
            read.display(),
            dest.display(),
            tool.display()
        ),
        &cwd,
        &home,
        &s,
    );
    assert_eq!(w.read, vec![read.clone(), tool.clone()]);
    assert_eq!(w.write, vec![dest.clone()]);
    assert!(w.not_widened.is_empty(), "{w:?}");

    // An interpreter's program file is run: read, never write.
    let w = widen_for(&format!("bash {}", tool.display()), &cwd, &home, &s);
    assert_eq!(w.read, vec![tool.clone()]);
    assert!(w.write.is_empty(), "{w:?}");

    // `~/notes` is listed as `<cwd>/~/notes` and `<home>/notes`: the first is inside the
    // scope and widens nothing. An option word read as a path inside the scope neither.
    let w = widen_for("ls -la ~/notes", &cwd, &home, &s);
    assert_eq!(w.read, vec![home.join("notes")]);
    assert!(w.write.is_empty() && w.not_widened.is_empty(), "{w:?}");

    // What a fixed deny or the scope's read-only entries cover is named, never widened.
    let w = widen_for(
        &format!(
            "cat {} > {} && touch {}",
            home.join(".ssh/id_rsa").display(),
            home.join(".fusor/settings.json").display(),
            cwd.join(".git/hooks/pre-commit").display(),
        ),
        &cwd,
        &home,
        &s,
    );
    assert!(w.read.is_empty() && w.write.is_empty(), "{w:?}");
    assert_eq!(w.not_widened.len(), 3, "{w:?}");
    assert!(
        w.not_widened
            .iter()
            .all(|n| n.reason == NotWidenedReason::Protected),
        "{w:?}"
    );
}

#[test]
fn widen_for_never_widens_standard_device_files() {
    let fx = Fx::new();
    let (s, cwd) = sidekick_scope(&fx);
    let home = fx.home();
    for command in [
        "cat /dev/null > /dev/null 2>/dev/stderr",
        "head -c 8 /dev/urandom < /dev/zero | tee /dev/stdout /dev/tty",
        "cat /dev/random /dev/stdin /dev/fd/3 > /dev/fd/1",
        "cp /dev/null x && echo hi >&2 2>/dev/null",
    ] {
        let w = widen_for(command, &cwd, &home, &s);
        assert_eq!(w, Widen::default(), "`{command}`");
    }
    // A device that is not one of the standard few is not exempt.
    let w = widen_for("cat /dev/disk0", &cwd, &home, &s);
    assert!(
        !w.read.is_empty() || !w.not_widened.is_empty(),
        "{w:?}: /dev/disk0 neither widened nor named"
    );
}

#[test]
fn widen_for_leaves_run_time_operands_and_outside_cwds() {
    let fx = Fx::new();
    let (s, cwd) = sidekick_scope(&fx);
    let home = fx.home();
    let outside = fx.file("outside/a");

    // `cat /outside/a $X`
    let w = widen_for(&format!("cat {} $X", outside.display()), &cwd, &home, &s);
    assert_eq!(w.read, vec![outside.clone()]);
    assert!(w.write.is_empty(), "{w:?}");
    assert_eq!(w.not_widened.len(), 1, "{w:?}");
    assert!(w.not_widened[0].operand.ends_with("$X"), "{w:?}");
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::RunTime);

    // `cd /x && make`: the working directory is named, never widened.
    let x = fx.dir("x");
    let w = widen_for(&format!("cd {} && make", x.display()), &cwd, &home, &s);
    assert!(w.read.is_empty() && w.write.is_empty(), "{w:?}");
    assert_eq!(w.not_widened.len(), 1, "{w:?}");
    assert_eq!(w.not_widened[0].operand, x.to_string_lossy());
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::OutsideCwd);

    // `cd /x && cat y`: the directory is still only named, but `y`, made absolute against
    // the directory it is read in, is a literal operand like any other (Ruling S21).
    fx.file("x/y");
    let w = widen_for(&format!("cd {} && cat y", x.display()), &cwd, &home, &s);
    assert_eq!(w.read, vec![x.join("y")]);
    assert!(w.write.is_empty(), "{w:?}");
    assert_eq!(w.not_widened.len(), 1, "{w:?}");
    assert_eq!(w.not_widened[0].reason, NotWidenedReason::OutsideCwd);

    // `..` after a `cd` is read against every directory the line may run in, so it names
    // the parent of an earlier working directory too. An operand an outside working
    // directory lies under is not widened: widening it would widen that directory, and
    // here all of home. Neither the read nor the write form widens home.
    let p = fx.dir("home/p/sub");
    let p = p.parent().unwrap().to_path_buf();
    fx.file("home/.zsh_history");
    fx.file("home/notes");
    for command in [
        format!("cd {}/sub && cd .. && ls", p.display()),
        format!("cd {} && cd sub && rm -rf ..", p.display()),
    ] {
        let w = widen_for(&command, &cwd, &home, &s);
        for r in w.read.iter().chain(&w.write) {
            assert!(!p.starts_with(r), "`{command}` widens {r:?}: {w:?}");
        }
        let mut widened = s.clone();
        assert!(widened.widen(&w, vec![]).is_empty(), "`{command}`");
        assert!(
            !widened.readable(&home.join(".zsh_history")),
            "`{command}`: {w:?}"
        );
        assert!(!widened.writable(&home.join("notes")), "`{command}`: {w:?}");
        assert!(
            w.not_widened
                .iter()
                .any(|n| n.reason == NotWidenedReason::OutsideCwd),
            "`{command}`: {w:?}"
        );
    }

    // A run-time write target and a run-time program: named, never widened.
    let w = widen_for("cat a > \"$OUT\" && $RUN", &cwd, &home, &s);
    assert!(w.read.is_empty() && w.write.is_empty(), "{w:?}");
    assert!(
        w.not_widened
            .iter()
            .any(|n| n.operand.ends_with("$OUT") && n.reason == NotWidenedReason::RunTime),
        "{w:?}"
    );
}

#[test]
fn widen_for_an_unparseable_command_widens_nothing() {
    let fx = Fx::new();
    let (s, cwd) = sidekick_scope(&fx);
    let home = fx.home();
    let outside = fx.file("outside/a");
    let o = outside.display();
    // Each names a path outside the scope that a parse would widen.
    assert_eq!(
        widen_for(&format!("cat {o}"), &cwd, &home, &s).read,
        vec![outside.clone()]
    );
    let many_dirs: String = (0..200)
        .map(|i| format!("cd {}/d{i}; ", fx.base.display()))
        .collect();
    for command in [
        // A syntax error.
        format!("cat {o} 'unterminated"),
        format!("cat {o} && ( echo"),
        // A nested script that cannot be parsed.
        format!("cat {o}; bash -c 'cat \"'"),
        // More working directories than the policy judges.
        format!("{many_dirs}cat {o}"),
    ] {
        assert!(
            fusor_policy::path_operands(&command, &cwd, &home).is_err(),
            "`{command}` parsed"
        );
        assert_eq!(
            widen_for(&command, &cwd, &home, &s),
            Widen::default(),
            "`{command}`"
        );
    }
}

/// Puts a mask in place under the project root and returns its path.
type MakeMask = fn(&Fx, &Path) -> PathBuf;

#[test]
fn deny_whose_links_cannot_be_walked_withholds_writes() {
    use std::os::unix::fs::PermissionsExt;
    // Each case puts a mask in the project root behind a link the builder cannot walk.
    let cases: [(&str, MakeMask); 5] = [
        ("control character in the link text", |_, root| {
            let link = root.join("conf");
            let text = PathBuf::from(std::ffi::OsString::from_vec(b"con\x01f".to_vec()));
            symlink(text, &link).unwrap();
            link.join(".env")
        }),
        // A mask given relative cannot be walked at all.
        ("a relative mask", |_, _| PathBuf::from("proj/.env")),
        ("41 links", |fx, root| {
            let real = fx.dir("proj/real");
            let mut next = real;
            for i in 0..41 {
                let l = root.join(format!("l{i}"));
                symlink(&next, &l).unwrap();
                next = l;
            }
            next.join(".env")
        }),
        ("a link into an unsearchable directory", |fx, root| {
            let locked = fx.dir("proj/locked/inner");
            let locked = locked.parent().unwrap().to_path_buf();
            symlink(locked.join("inner"), root.join("in")).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            root.join("in/.env")
        }),
        ("a mask whose own directory is unsearchable", |fx, _| {
            let locked = fx.dir("proj/shut");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            locked.join(".env")
        }),
    ];
    for (what, make) in cases {
        let fx = Fx::new();
        let root = fx.plain_repo();
        let home = fx.home();
        let mask = make(&fx, &root);
        let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
        inputs.masks = vec![mask];
        let mut s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
        // The sidekick and gate scopes walk their masks the same way.
        let (task, objects) = fx.task();
        let side = ScopePolicy::sidekick(
            &task,
            &objects,
            &fx.shared(&settings()),
            inputs.masks.clone(),
            &fx.fixed(),
        );
        for d in ["proj/locked", "proj/shut"] {
            let _ = fs::set_permissions(fx.p(d), fs::Permissions::from_mode(0o755));
        }
        assert!(s.writes_withheld(), "{what}: lead writes not withheld");
        assert!(s.write.is_empty(), "{what}");
        assert!(
            side.writes_withheld(),
            "{what}: sidekick writes not withheld"
        );
        assert!(side.write.is_empty(), "{what}");
        // Widening grants no write: not by a command's text, nor by the scope.
        let out = fx.dir("out");
        let w = widen_for(
            &format!("touch {}/f {}/g", out.display(), root.display()),
            &root,
            &home,
            &s,
        );
        assert!(w.write.is_empty(), "{what}: {w:?}");
        assert!(
            w.not_widened
                .iter()
                .any(|n| n.reason == NotWidenedReason::Protected),
            "{what}: {w:?}"
        );
        let refused = s.widen(
            &Widen {
                read: vec![],
                write: vec![out.clone(), root.clone()],
                not_widened: vec![],
            },
            vec![],
        );
        assert_eq!(refused.len(), 2, "{what}");
        assert!(!s.writable(&out.join("f")) && !s.writable(&root.join("src/a.rs")));
    }

    // A fixed deny reached the same ways: `~/.ssh` behind a control-character link, with
    // the project root at home. The link itself is still pinned.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let home = fx.home();
    let text = PathBuf::from(std::ffi::OsString::from_vec(b"ss\x01h".to_vec()));
    symlink(&text, home.join(".ssh")).unwrap();
    fx.file("home/.git/HEAD");
    fx.dir("home/.git/hooks");
    let mut s = ScopePolicy::lead(
        &fx.lead_inputs(&home, Some(plain_git(&home))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    assert!(s.writes_withheld(), "a fixed deny's control-character link");
    assert!(
        s.links_must_stay
            .contains(&(home.join(".ssh"), text.clone())),
        "{:?}",
        s.links_must_stay
    );
    let refused = s.widen(
        &Widen {
            read: vec![],
            write: vec![root.clone()],
            not_widened: vec![],
        },
        vec![],
    );
    assert_eq!(refused, vec![root.clone()]);

    // `~/.fusor` linked into a directory the builder cannot search.
    let fx = Fx::new();
    let root = fx.plain_repo();
    let home = fx.home();
    let locked = fx.dir("home/locked/fusor");
    let locked = locked.parent().unwrap().to_path_buf();
    symlink("locked/fusor", home.join(".fusor")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let s = ScopePolicy::lead(
        &fx.lead_inputs(&root, Some(plain_git(&root))),
        &fx.shared(&settings()),
        &fx.fixed(),
    );
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        s.writes_withheld(),
        "a fixed deny linked into a locked directory"
    );

    // A widening whose mask walk fails widens nothing (Ruling S21): a mask under the
    // widened roots behind a control-character link, or behind 41 links.
    let bad: [(&str, MakeMask); 2] = [
        ("control character in the link text", |_, out| {
            let text = PathBuf::from(std::ffi::OsString::from_vec(b"con\x01f".to_vec()));
            symlink(text, out.join("conf")).unwrap();
            out.join("conf/.env")
        }),
        ("41 links", |fx, out| {
            let mut next = fx.dir("out/real");
            for i in 0..41 {
                let l = out.join(format!("l{i}"));
                symlink(&next, &l).unwrap();
                next = l;
            }
            next.join(".env")
        }),
    ];
    for (what, make) in bad {
        let fx = Fx::new();
        let (mut s, _) = sidekick_scope(&fx);
        let out = fx.dir("out");
        let seen = fx.dir("seen");
        let mask = make(&fx, &out);
        let widen = Widen {
            read: vec![seen.clone()],
            write: vec![out.clone()],
            not_widened: vec![],
        };
        // The same widening with a mask that can be walked grants both.
        let mut good = s.clone();
        assert!(good.widen(&widen, vec![out.join(".env")]).is_empty());
        assert!(good.writable(&out.join("f")) && good.readable(&seen.join("f")));

        let refused = s.widen(&widen, vec![mask]);
        assert_eq!(refused, vec![seen.clone(), out.clone()], "{what}");
        assert!(!s.writable(&out.join("f")), "{what}");
        assert!(!s.readable(&out.join("f")), "{what}");
        assert!(!s.readable(&seen.join("f")), "{what}");
    }

    // A loop is walked to its end: every link is pinned and nothing is withheld.
    let fx = Fx::new();
    let root = fx.plain_repo();
    symlink("loop-b", root.join("loop-a")).unwrap();
    symlink("loop-a", root.join("loop-b")).unwrap();
    let mut inputs = fx.lead_inputs(&root, Some(plain_git(&root)));
    inputs.masks = vec![root.join("loop-a/.env")];
    let s = ScopePolicy::lead(&inputs, &fx.shared(&settings()), &fx.fixed());
    assert!(!s.writes_withheld());
    for l in ["loop-a", "loop-b"] {
        assert!(s.links_must_stay.contains(&link_text(&root.join(l))), "{l}");
    }
}
