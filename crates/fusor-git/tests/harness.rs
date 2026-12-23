//! The harness repo, the three git runners and hand-built borrower checkouts, against real git.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::Fixture;
use fusor_git::{
    Borrower, BorrowerFactory, CheckoutFactory, FreshBorrower, GitError, HarnessGit, HarnessRepo,
    LandingLock, ObjectFormat, TasksRoot, UserEnv, UserRepo,
};
use fusor_protocol::journal::BranchState;
use fusor_protocol::task::GitSha;

const BASE_PIN: &str = "refs/fusor/base/s1/t1";

fn harness(fx: &Fixture, user: &UserRepo) -> HarnessRepo {
    HarnessRepo::open_or_create(&fx.fusor, user).unwrap()
}

fn fed_harness(fx: &Fixture, repo: &Path) -> (UserRepo, HarnessRepo) {
    let user = fx.discover(repo);
    let h = harness(fx, &user);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    h.feed(&user, &lock).unwrap();
    (user, h)
}

/// The fixture's tasks root, created if missing.
fn tasks(fx: &Fixture) -> TasksRoot {
    let root = fx.root.join("tasks");
    fs::create_dir_all(&root).unwrap();
    TasksRoot::open(&root).unwrap()
}

fn build(fx: &Fixture, h: &HarnessRepo, name: &str, pin: &str, at: &GitSha) -> Borrower {
    let root = tasks(fx);
    FreshBorrower::build(h, &root, &root.path().join(name), pin, at)
        .unwrap()
        .hand_over()
}

/// Every file under `dir`, relative to it.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path().strip_prefix(dir).unwrap().to_path_buf());
            }
        }
    }
    out.sort();
    out
}

fn fsck(fx: &Fixture, git_dir: &Path) {
    fx.git_dir(git_dir, &["fsck", "--strict"]);
}

#[test]
fn harness_repo_has_no_user_hooks_or_config() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fs::write(repo.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();
    fx.git(&repo, &["config", "alias.userfoo", "status"]);
    let h = harness(&fx, &fx.discover(&repo));

    assert!(!h.path().join("hooks/pre-commit").exists());
    let config = fs::read_to_string(h.path().join("config")).unwrap();
    assert!(!config.contains("userfoo"), "{config}");
}

#[test]
fn harness_repo_never_autogc() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let h = harness(&fx, &fx.discover(&repo));
    assert_eq!(fx.git_dir(h.path(), &["config", "--get", "gc.auto"]), "0");
}

#[test]
fn harness_git_ignores_global_config() {
    let fx = Fixture::new();
    let probe = "[i18n]\n\tcommitEncoding = ISO-8859-1\n";
    fx.global_config(probe);
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);

    // Plant the setting wherever a HOME-relative global config could be read from.
    let home = h.git().empty_home().to_path_buf();
    fs::write(home.join(".gitconfig"), probe).unwrap();
    fs::create_dir_all(home.join(".config/git")).unwrap();
    fs::write(home.join(".config/git/config"), probe).unwrap();

    let head = user.head().unwrap();
    let tree = h.resolve(&format!("{head}^{{tree}}")).unwrap().unwrap();
    let commit = h.commit_tree(&tree, &[head], "probe\n").unwrap();
    let text = fx.git_dir(h.path(), &["cat-file", "commit", commit.as_str()]);
    assert!(!text.contains("encoding"), "global config was read: {text}");
}
#[test]
fn harness_git_refuses_a_dir_outside_repos() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fs::create_dir_all(fx.fusor.join("repos")).unwrap();
    for bad in [
        repo.join(".git"),
        fx.fusor.clone(),
        fx.fusor.join("repos"),
        fx.fusor.join("repos/../sessions"),
    ] {
        assert!(
            matches!(HarnessGit::new(&fx.fusor, &bad), Err(GitError::Refused(_))),
            "{}",
            bad.display()
        );
    }
    // A link under repos/ that points out of it is refused too.
    symlink(repo.join(".git"), fx.fusor.join("repos/link.git")).unwrap();
    assert!(HarnessGit::new(&fx.fusor, &fx.fusor.join("repos/link.git")).is_err());
}

#[test]
fn concurrent_open_or_create_yields_one_whole_repo() {
    let fx = Arc::new(Fixture::new());
    let repo = fx.user_repo("u");
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let fx = Arc::clone(&fx);
            let repo = repo.clone();
            std::thread::spawn(move || {
                let user = fx.discover(&repo);
                HarnessRepo::open_or_create(&fx.fusor, &user)
                    .unwrap()
                    .path()
                    .to_path_buf()
            })
        })
        .collect();
    let paths: Vec<PathBuf> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(paths[0], paths[1]);
    fsck(&fx, &paths[0]);
    let left: Vec<_> = fs::read_dir(fx.fusor.join("repos"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn borrower_borrows_objects_and_has_one_ref() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let base = user.head().unwrap();
    let b = build(&fx, &h, "t1", BASE_PIN, &base);

    let git_dir = b.dir().join(".git");
    assert_eq!(
        files_under(&git_dir.join("objects")),
        vec![PathBuf::from("info/alternates")]
    );
    assert_eq!(
        fs::read_to_string(git_dir.join("objects/info/alternates")).unwrap(),
        format!("{}\n", h.path().join("objects").display())
    );
    assert_eq!(fx.refs(&git_dir), vec![format!("{base} refs/heads/task")]);
    assert_eq!(fx.git(b.dir(), &["rev-parse", "HEAD"]), base.as_str());
    assert_eq!(
        fs::read_to_string(b.dir().join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(b.base(), &base);
    fsck(&fx, &git_dir);
}

#[test]
fn borrower_build_leaves_harness_head_and_refs_unchanged() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let base = user.head().unwrap();
    let head_before = fs::read(h.path().join("HEAD")).unwrap();
    let refs_before = fx.refs(h.path());

    build(&fx, &h, "t1", BASE_PIN, &base);

    assert_eq!(fs::read(h.path().join("HEAD")).unwrap(), head_before);
    let mut expected = refs_before;
    expected.push(format!("{base} {BASE_PIN}"));
    expected.sort_by_key(|l| l.split_once(' ').unwrap().1.to_owned());
    assert_eq!(fx.refs(h.path()), expected);
    let config = fs::read_to_string(h.path().join("config")).unwrap();
    assert!(config.contains("bare = true"), "{config}");
}

#[test]
fn borrower_base_is_pinned() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let base = user.head().unwrap();
    build(&fx, &h, "t1", BASE_PIN, &base);
    assert_eq!(
        fx.git_dir(h.path(), &["rev-parse", BASE_PIN]),
        base.as_str()
    );
    h.unpin(BASE_PIN).unwrap();
    assert!(
        fx.git_output(
            &fx.root,
            &[
                &format!("--git-dir={}", h.path().display()),
                "rev-parse",
                "--verify",
                "-q",
                BASE_PIN
            ]
        )
        .stdout
        .is_empty()
    );
}

#[test]
fn shallow_user_repo_copies_shallow_file() {
    let fx = Fixture::new();
    let upstream = fx.user_repo("upstream");
    fx.commit(&upstream, "a.txt", "a\n");
    fx.commit(&upstream, "b.txt", "b\n");
    let url = format!("file://{}", upstream.display());
    let repo = fx.root.join("u");
    fx.git(
        &fx.root,
        &["clone", "-q", "--depth", "1", &url, repo.to_str().unwrap()],
    );
    let (user, h) = fed_harness(&fx, &repo);
    assert!(h.is_shallow());
    let base = user.head().unwrap();
    let b = build(&fx, &h, "t1", BASE_PIN, &base);
    assert_eq!(
        fs::read(b.dir().join(".git/shallow")).unwrap(),
        fs::read(h.path().join("shallow")).unwrap()
    );
    fsck(&fx, &b.dir().join(".git"));
    assert_eq!(fx.git(b.dir(), &["status", "--porcelain"]), "");
}

#[test]
fn sha256_borrowers_share_the_harness_format() {
    let fx = Fixture::new();
    let repo = fx.user_repo_with("u", &["--object-format=sha256"]);
    let (user, h) = fed_harness(&fx, &repo);
    assert_eq!(h.hash_object_format(), ObjectFormat::Sha256);
    let base = user.head().unwrap();
    assert_eq!(base.as_str().len(), 64);

    let task = build(&fx, &h, "t1", BASE_PIN, &base);
    let gate = build(&fx, &h, "gate1", "refs/fusor/gate/s1/1", &base);
    for b in [&task, &gate] {
        assert_eq!(
            fx.git(b.dir(), &["rev-parse", "--show-object-format"]),
            "sha256"
        );
        assert_eq!(fx.git(b.dir(), &["rev-parse", "HEAD"]), base.as_str());
        fsck(&fx, &b.dir().join(".git"));
    }
}

fn assert_refused(fx: &Fixture, repo: &Path, what: &str) {
    match UserRepo::discover_with(repo, UserEnv::isolated(&fx.home)) {
        Err(GitError::Refused(msg)) => assert!(msg.contains(what), "{msg}"),
        other => panic!("expected a refusal naming {what}, got {other:?}"),
    }
}

#[test]
fn partial_clone_user_repo_is_refused() {
    let fx = Fixture::new();
    let a = fx.user_repo("a");
    fx.git(&a, &["config", "remote.origin.promisor", "true"]);
    assert_refused(&fx, &a, "partial clone");

    let b = fx.user_repo("b");
    fx.git(&b, &["config", "core.repositoryformatversion", "1"]);
    fx.git(&b, &["config", "extensions.partialClone", "origin"]);
    assert_refused(&fx, &b, "partial clone");
}

#[test]
fn sparse_checkout_user_repo_is_refused() {
    let fx = Fixture::new();
    let a = fx.user_repo("a");
    fx.git(&a, &["sparse-checkout", "set", "src"]);
    assert_refused(&fx, &a, "sparse checkout");

    let b = fx.user_repo("b");
    fx.git(&b, &["config", "extensions.worktreeConfig", "true"]);
    fx.git(&b, &["config", "--worktree", "core.sparseCheckout", "true"]);
    assert_refused(&fx, &b, "sparse checkout");
}

#[test]
fn autocrlf_true_user_repo_is_refused() {
    let fx = Fixture::new();
    let a = fx.user_repo("a");
    fx.git(&a, &["config", "core.autocrlf", "true"]);
    assert_refused(&fx, &a, "core.autocrlf");

    // Set globally, it counts too.
    let b = fx.user_repo("b");
    fx.global_config("[core]\n\tautocrlf = true\n");
    assert_refused(&fx, &b, "core.autocrlf");
}

#[test]
fn branch_state_reads_symbolic_ref_and_detached_head() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let user = fx.discover(&repo);
    assert_eq!(
        user.branch().unwrap(),
        BranchState::Branch("refs/heads/main".into())
    );
    let head = user.head().unwrap();
    fx.git(&repo, &["checkout", "-q", "--detach"]);
    assert_eq!(user.branch().unwrap(), BranchState::Detached(head.clone()));
    assert_eq!(user.head().unwrap(), head);
}

#[test]
fn program_paths_resolve_relative_hooks_path() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fx.git(&repo, &["config", "core.hooksPath", ".githooks"]);
    fx.git(
        &repo,
        &["config", "merge.ours.driver", "./scripts/merge.sh %O %A %B"],
    );
    fx.git(
        &repo,
        &["config", "filter.lfs.clean", "git-lfs clean -- %f"],
    );
    let paths = fx.discover(&repo).program_paths().unwrap();
    assert!(
        paths.contains(&("core.hookspath".into(), PathBuf::from(".githooks"))),
        "{paths:?}"
    );
    assert!(
        paths.contains(&(
            "merge.ours.driver".into(),
            PathBuf::from("scripts/merge.sh")
        )),
        "{paths:?}"
    );
    // A program found on PATH is not in the tree.
    assert!(
        !paths.iter().any(|(k, _)| k == "filter.lfs.clean"),
        "{paths:?}"
    );
    for known in [".husky", "lefthook.yml", ".pre-commit-config.yaml"] {
        assert!(
            paths.iter().any(|(_, p)| p == Path::new(known)),
            "{known}: {paths:?}"
        );
    }
}

#[test]
fn program_paths_read_global_hooks_path() {
    let fx = Fixture::new();
    fx.global_config(
        "[core]\n\thooksPath = .hooks\n[diff \"x\"]\n\ttextconv = /opt/outside/conv\n",
    );
    let repo = fx.user_repo("u");
    let paths = fx.discover(&repo).program_paths().unwrap();
    assert!(
        paths.contains(&("core.hookspath".into(), PathBuf::from(".hooks"))),
        "{paths:?}"
    );
    assert!(
        !paths.iter().any(|(k, _)| k == "diff.x.textconv"),
        "{paths:?}"
    );

    // An absolute hooks path outside the repo is left out.
    let fx = Fixture::new();
    fx.global_config(&format!(
        "[core]\n\thooksPath = {}\n",
        fx.root.join("elsewhere").display()
    ));
    let repo = fx.user_repo("u");
    let paths = fx.discover(&repo).program_paths().unwrap();
    assert!(
        !paths.iter().any(|(k, _)| k == "core.hookspath"),
        "{paths:?}"
    );
}

#[test]
fn borrower_build_refuses_an_existing_dir() {
    let fx = Fixture::new();
    let victim = fx.user_repo("victim");
    let victim_head = fs::read(victim.join(".git/HEAD")).unwrap();
    let victim_refs = fx.refs(&victim.join(".git"));
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let refs_before = fx.refs(h.path());

    // A planted checkout whose .git redirects into the victim repo.
    let parent = fx.root.join("tasks");
    let dir = parent.join("gate1");
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(
        dir.join(".git/commondir"),
        format!("{}\n", victim.join(".git").display()),
    )
    .unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let base = user.head().unwrap();
    let err =
        FreshBorrower::build(&h, &tasks(&fx), &dir, "refs/fusor/gate/s1/1", &base).unwrap_err();
    assert!(err.to_string().contains("exists"), "{err}");
    assert_eq!(fs::read(victim.join(".git/HEAD")).unwrap(), victim_head);
    assert_eq!(fx.refs(&victim.join(".git")), victim_refs);
    assert_eq!(fx.refs(h.path()), refs_before, "no pin is left");
    assert!(
        dir.join(".git/commondir").exists(),
        "the planted dir is left alone"
    );
}

#[test]
fn borrower_build_refuses_a_symlinked_parent() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let tasks_root = tasks(&fx);
    let root = tasks_root.path().to_path_buf();
    let real = fx.root.join("real");
    fs::create_dir_all(real.join("g")).unwrap();
    let refs_before = fx.refs(h.path());
    let base = user.head().unwrap();

    // The parent itself is a link.
    symlink(&real, root.join("link")).unwrap();
    assert!(FreshBorrower::build(&h, &tasks_root, &root.join("link/t1"), BASE_PIN, &base).is_err());
    // A link earlier in the path, before the final directory.
    symlink(&real, root.join("s1")).unwrap();
    assert!(FreshBorrower::build(&h, &tasks_root, &root.join("s1/g/t1"), BASE_PIN, &base).is_err());
    // A path outside the tasks root.
    assert!(FreshBorrower::build(&h, &tasks_root, &real.join("t1"), BASE_PIN, &base).is_err());
    assert!(!real.join("t1").exists() && !real.join("g/t1").exists());
    assert_eq!(fx.refs(h.path()), refs_before);
}

#[test]
fn ignore_sources_read_global_excludes_file() {
    let fx = Fixture::new();
    let excludes = fx.home.join("global-ignore");
    fs::write(&excludes, "*.log\n").unwrap();
    fx.global_config(&format!(
        "[core]\n\texcludesFile = {}\n\tignorecase = true\n",
        excludes.display()
    ));
    let repo = fx.user_repo("u");
    let s = fx.discover(&repo).ignore_sources().unwrap();
    assert_eq!(s.excludes_file, Some(excludes));
    assert_eq!(s.info_exclude, vec![repo.join(".git/info/exclude")]);
    assert!(s.extra.is_empty());

    // `~/` is expanded against the user's HOME.
    fx.global_config("[core]\n\texcludesFile = ~/global-ignore\n");
    let s = fx.discover(&repo).ignore_sources().unwrap();
    assert_eq!(s.excludes_file, Some(fx.home.join("global-ignore")));
}

#[test]
fn case_collisions_are_reported_as_repo_problem() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    // Committed through the index, so this works on a case-insensitive filesystem too.
    let blob = fx.git(&repo, &["hash-object", "-w", "--stdin"]);
    for name in ["README", "readme"] {
        fx.git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{name}"),
            ],
        );
    }
    fx.git(&repo, &["commit", "-q", "-m", "collide"]);
    let (user, h) = fed_harness(&fx, &repo);
    let b = build(&fx, &h, "t1", BASE_PIN, &user.head().unwrap());
    assert_eq!(
        b.case_collisions(),
        vec![vec![PathBuf::from("README"), PathBuf::from("readme")]]
    );
}

#[test]
fn user_repo_index_is_untouched_by_feed() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let index = repo.join(".git/index");
    let bytes = fs::read(&index).unwrap();
    let mtime = fs::metadata(&index).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));

    let (user, h) = fed_harness(&fx, &repo);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    h.feed(&user, &lock).unwrap();

    assert_eq!(fs::read(&index).unwrap(), bytes);
    assert_eq!(fs::metadata(&index).unwrap().modified().unwrap(), mtime);
    assert_eq!(
        fx.git_dir(h.path(), &["rev-parse", "refs/fusor/user/heads/main"]),
        user.head().unwrap().as_str()
    );
}

#[test]
fn user_branch_named_fusor_does_not_block_integration_refs() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fx.git(&repo, &["branch", "fusor"]);
    let (user, h) = fed_harness(&fx, &repo);
    let head = user.head().unwrap();
    h.update_ref("refs/fusor/integration/s1", &head, None)
        .unwrap();
    assert_eq!(
        fx.git_dir(h.path(), &["rev-parse", "refs/fusor/integration/s1"]),
        head.as_str()
    );
}

#[test]
fn linked_worktree_shares_the_harness_repo() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let main_head = fx.head(&repo);
    let wt = fx.root.join("wt");
    fx.git(
        &repo,
        &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()],
    );
    let wt_head = fx.commit(&wt, "side.txt", "side\n");
    assert_ne!(main_head, wt_head);

    let (u_main, h_main) = fed_harness(&fx, &repo);
    let (u_wt, h_wt) = fed_harness(&fx, &wt);
    assert_eq!(h_main.path(), h_wt.path());
    assert_eq!(u_main.head().unwrap(), main_head);
    assert_eq!(u_wt.head().unwrap(), wt_head);

    let heads: Vec<String> = fx
        .refs(h_main.path())
        .into_iter()
        .filter(|l| l.contains(" refs/fusor/user/head/"))
        .map(|l| l.split_once(' ').unwrap().0.to_owned())
        .collect();
    assert_eq!(heads.len(), 2, "{heads:?}");
    assert!(heads.contains(&main_head.to_string()));
    assert!(heads.contains(&wt_head.to_string()));
}

#[test]
fn stale_temp_clone_is_removed() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let user = fx.discover(&repo);
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let repos = fx.fusor.join("repos");
    let stale = repos.join(format!(".tmp-{}-{dead}-x", user.repo_hash()));
    let live = repos.join(format!(
        ".tmp-{}-{}-y",
        user.repo_hash(),
        std::process::id()
    ));
    fs::create_dir_all(stale.join("objects")).unwrap();
    fs::create_dir_all(&live).unwrap();

    harness(&fx, &user);
    assert!(!stale.exists());
    assert!(live.exists(), "a running process's temp clone is kept");
}

#[test]
fn low_disk_refuses_the_harness_clone() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let user = fx.discover(&repo);
    let err = HarnessRepo::open_or_create_with_probe(&fx.fusor, &user, |_| Ok(12_345)).unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, GitError::Refused(_)), "{msg}");
    assert!(msg.contains("12345"), "{msg}");
    let counts = fx.git(&repo, &["count-objects", "-v"]);
    let kib = |key: &str| -> u64 {
        counts
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let need = (kib("size:") + kib("size-pack:")) * 1024 + (1 << 30);
    assert!(msg.contains(&need.to_string()), "{msg} should name {need}");
    assert!(
        !fx.fusor
            .join(format!("repos/{}.git", user.repo_hash()))
            .exists()
    );
}

#[test]
fn conversion_attrs_name_filtered_paths() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fx.commit(
        &repo,
        ".gitattributes",
        "*.bin filter=lfs\n*.bat eol=crlf\n*.txt text\n",
    );
    let with_attrs = fx.head(&repo);
    let user = fx.discover(&repo);
    let attrs = user
        .conversion_attrs(
            &[
                PathBuf::from("a.bin"),
                PathBuf::from("b.bat"),
                PathBuf::from("c.txt"),
                PathBuf::from("README.md"),
            ],
            &with_attrs,
        )
        .unwrap();
    assert_eq!(
        attrs.keys().collect::<Vec<_>>(),
        vec![Path::new("a.bin"), Path::new("b.bat")]
    );
    assert!(attrs[Path::new("a.bin")].contains("filter=lfs"));
    assert!(attrs[Path::new("b.bat")].contains("eol=crlf"));

    // The attributes come from the commit asked for, not the user's live HEAD: a commit that
    // drops the filter line does not unflag a.bin when the older commit is named.
    fx.commit(&repo, ".gitattributes", "");
    let now = user
        .conversion_attrs(&[PathBuf::from("a.bin")], &fx.head(&repo))
        .unwrap();
    assert!(now.is_empty(), "{now:?}");
    let then = user
        .conversion_attrs(&[PathBuf::from("a.bin")], &with_attrs)
        .unwrap();
    assert!(then[Path::new("a.bin")].contains("filter=lfs"));
}

#[test]
fn checkout_factory_builds_a_borrower() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let factory: Arc<dyn CheckoutFactory> =
        Arc::new(BorrowerFactory::new(Arc::new(h), &tasks(&fx)));
    let base = user.head().unwrap();
    fs::create_dir_all(fx.root.join("tasks")).unwrap();
    let b = factory
        .checkout(&base, &fx.root.join("tasks/t1"), BASE_PIN)
        .unwrap();
    assert_eq!(b.base(), &base);
    assert!(b.dir().join("src/lib.rs").exists());
}

#[test]
fn feed_survives_a_branch_replaced_by_a_subpath() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fx.git(&repo, &["branch", "feature"]);
    let wt = fx.root.join("wt");
    fx.git(
        &repo,
        &["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()],
    );
    let (_, h) = fed_harness(&fx, &wt);
    let (user, h) = {
        drop(h);
        fed_harness(&fx, &repo)
    };
    let base = user.head().unwrap();
    build(&fx, &h, "t1", BASE_PIN, &base);
    h.update_ref("refs/fusor/integration/s1", &base, None)
        .unwrap();
    let heads_before = fx
        .refs(h.path())
        .into_iter()
        .filter(|l| l.contains(" refs/fusor/user/head/"))
        .count();
    assert_eq!(heads_before, 2);

    // `feature` becomes `feature/x`, and `main` moves on.
    fx.git(&repo, &["branch", "-D", "feature"]);
    fx.git(&repo, &["branch", "feature/x"]);
    let lock = LandingLock::for_tests(&fx.fusor, &user).unwrap();
    h.feed(&user, &lock).unwrap();
    let new_head = fx.commit(&repo, "next.txt", "next\n");
    h.feed(&user, &lock).unwrap();

    let refs = fx.refs(h.path());
    let has = |r: &str| refs.iter().any(|l| l.ends_with(&format!(" {r}")));
    assert!(has("refs/fusor/user/heads/feature/x"), "{refs:?}");
    assert!(!has("refs/fusor/user/heads/feature"), "{refs:?}");
    assert_eq!(
        fx.git_dir(h.path(), &["rev-parse", "refs/fusor/user/heads/main"]),
        new_head.as_str()
    );
    // The prune never touches pins, integration refs or the other work tree's HEAD.
    assert!(has(BASE_PIN), "{refs:?}");
    assert!(has("refs/fusor/integration/s1"), "{refs:?}");
    let heads_after = refs
        .iter()
        .filter(|l| l.contains(" refs/fusor/user/head/"))
        .count();
    assert_eq!(heads_after, 2, "{refs:?}");
}

#[test]
fn harness_repo_never_auto_maintains() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let h = harness(&fx, &fx.discover(&repo));
    assert_eq!(
        fx.git_dir(h.path(), &["config", "--get", "maintenance.auto"]),
        "false"
    );
}

fn program_keys(paths: &[(String, PathBuf)], key: &str) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, p)| p.clone())
        .collect()
}

#[test]
fn program_paths_flag_scripts_run_through_an_interpreter() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fs::write(repo.join("run.sh"), "#!/bin/sh\n").unwrap();
    for (key, value) in [
        ("filter.x.clean", "python3 tools/clean.py %f"),
        (
            "merge.m.driver",
            "node --no-warnings scripts/merge.js %O %A %B",
        ),
        ("diff.y.textconv", "sh run.sh"),
        ("filter.z.smudge", "git-lfs smudge --config=conf/lfs.cfg %f"),
        ("filter.n.clean", "cat"),
        ("filter.n.smudge", "tr -d '\\r'"),
    ] {
        fx.git(&repo, &["config", key, value]);
    }
    let paths = fx.discover(&repo).program_paths().unwrap();
    assert_eq!(
        program_keys(&paths, "filter.x.clean"),
        vec![PathBuf::from("tools/clean.py")]
    );
    assert_eq!(
        program_keys(&paths, "merge.m.driver"),
        vec![PathBuf::from("scripts/merge.js")]
    );
    assert_eq!(
        program_keys(&paths, "diff.y.textconv"),
        vec![PathBuf::from("run.sh")]
    );
    assert_eq!(
        program_keys(&paths, "filter.z.smudge"),
        vec![PathBuf::from("conf/lfs.cfg")]
    );
    assert!(
        program_keys(&paths, "filter.n.clean").is_empty(),
        "{paths:?}"
    );
    assert!(
        program_keys(&paths, "filter.n.smudge").is_empty(),
        "{paths:?}"
    );
}

#[test]
fn program_paths_cover_other_command_settings() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    for (key, value) in [
        ("diff.y.command", "./tools/diffy"),
        ("gpg.program", "./tools/sign"),
        ("gpg.ssh.program", "tools/ssh-sign"),
        ("core.sshCommand", "ssh -F conf/ssh_config"),
        ("credential.helper", "!tools/cred.sh get"),
        ("core.editor", "tools/edit"),
        ("core.pager", "tools/page"),
        ("sequence.editor", "tools/seq"),
        ("alias.x", "!scripts/x.sh"),
        ("alias.st", "status tools/not-a-program"),
    ] {
        fx.git(&repo, &["config", key, value]);
    }
    let paths = fx.discover(&repo).program_paths().unwrap();
    for (key, path) in [
        ("diff.y.command", "tools/diffy"),
        ("gpg.program", "tools/sign"),
        ("gpg.ssh.program", "tools/ssh-sign"),
        ("core.sshcommand", "conf/ssh_config"),
        ("credential.helper", "tools/cred.sh"),
        ("core.editor", "tools/edit"),
        ("core.pager", "tools/page"),
        ("sequence.editor", "tools/seq"),
        ("alias.x", "scripts/x.sh"),
    ] {
        assert_eq!(
            program_keys(&paths, key),
            vec![PathBuf::from(path)],
            "{key}: {paths:?}"
        );
    }
    assert!(program_keys(&paths, "alias.st").is_empty(), "{paths:?}");
}

#[test]
fn program_paths_keep_an_in_tree_link_that_points_out() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let outside = fx.root.join("outside-hooks");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, repo.join(".githooks")).unwrap();
    fx.git(&repo, &["config", "core.hooksPath", ".githooks"]);
    let paths = fx.discover(&repo).program_paths().unwrap();
    assert_eq!(
        program_keys(&paths, "core.hookspath"),
        vec![PathBuf::from(".githooks")]
    );
}

#[test]
fn runners_ignore_the_parent_git_environment() {
    const NAME: &str = "runners_ignore_the_parent_git_environment";
    if common::is_child() {
        // GIT_DIR, GIT_WORK_TREE and an injected alias point at the victim repo; none of
        // them may reach discovery, the harness repo, feed or a borrower build.
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        let user = fx.discover(&repo);
        assert_eq!(user.root(), repo.as_path());
        assert_eq!(user.head().unwrap(), fx.head(&repo));
        let (user, h) = fed_harness(&fx, &repo);
        let base = user.head().unwrap();
        let tree = h.resolve(&format!("{base}^{{tree}}")).unwrap().unwrap();
        let probe = h.commit_tree(&tree, &[], "probe\n").unwrap();
        let text = fx.git_dir(h.path(), &["cat-file", "commit", probe.as_str()]);
        assert!(
            !text.contains("encoding"),
            "injected config was read: {text}"
        );
        let b = build(&fx, &h, "t1", BASE_PIN, &base);
        assert_eq!(fx.git(b.dir(), &["rev-parse", "HEAD"]), base.as_str());
        return;
    }
    let fx = Fixture::new();
    let victim = fx.user_repo("victim");
    let victim_head = fs::read(victim.join(".git/HEAD")).unwrap();
    let victim_refs = fx.refs(&victim.join(".git"));
    let victim_index = fs::read(victim.join(".git/index")).unwrap();
    common::rerun_in_child(
        NAME,
        &[
            ("GIT_DIR", victim.join(".git").into()),
            ("GIT_WORK_TREE", victim.clone().into()),
            ("GIT_INDEX_FILE", victim.join(".git/index").into()),
            ("GIT_CONFIG_COUNT", "1".into()),
            ("GIT_CONFIG_KEY_0", "i18n.commitEncoding".into()),
            ("GIT_CONFIG_VALUE_0", "ISO-8859-1".into()),
        ],
    );
    assert_eq!(fs::read(victim.join(".git/HEAD")).unwrap(), victim_head);
    assert_eq!(fx.refs(&victim.join(".git")), victim_refs);
    assert_eq!(fs::read(victim.join(".git/index")).unwrap(), victim_index);
}

#[test]
fn borrower_refuses_a_tree_with_an_hfs_git_name() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let blob = fx.git(&repo, &["hash-object", "-w", "--stdin"]);
    // ".git" with a zero-width non-joiner, which HFS+ ignores.
    let tree = {
        let out = std::process::Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &fx.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&repo)
            .arg("mktree")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin
                    .take()
                    .unwrap()
                    .write_all(format!("100644 blob {blob}\t.g\u{200c}it\n").as_bytes())?;
                c.wait_with_output()
            })
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let commit = fx.git(&repo, &["commit-tree", &tree, "-m", "hfs"]);
    fx.git(&repo, &["branch", "hfs", &commit]);
    let (_, h) = fed_harness(&fx, &repo);
    let refs_before = fx.refs(h.path());

    let root = tasks(&fx);
    let parent = root.path().to_path_buf();
    let at = GitSha::parse(&commit).unwrap();
    assert!(FreshBorrower::build(&h, &root, &parent.join("t1"), BASE_PIN, &at).is_err());
    // A failed build leaves no directory and no pin.
    assert!(!parent.join("t1").exists());
    assert_eq!(fx.refs(h.path()), refs_before);
}

#[test]
fn recovery_does_not_follow_a_symbolic_pin_or_remove_a_pin_that_moved() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let first = fx.head(&repo);
    let second = fx.commit(&repo, "next.txt", "next\n");
    let (_, h) = fed_harness(&fx, &repo);
    let other = "refs/fusor/base/s2/t1";
    assert_eq!(h.direct_ref(BASE_PIN).unwrap(), None);
    h.pin(other, &first).unwrap();
    fx.git_dir(h.path(), &["symbolic-ref", BASE_PIN, other]);
    assert!(h.direct_ref(BASE_PIN).is_err());
    assert!(h.unpin_if(BASE_PIN, &first).is_err());
    assert_eq!(h.direct_ref(other).unwrap(), Some(first.clone()));
    h.update_ref(other, &second, Some(&first)).unwrap();
    assert!(h.unpin_if(other, &first).is_err());
    assert_eq!(h.direct_ref(other).unwrap(), Some(second.clone()));
    h.unpin_if(other, &second).unwrap();
    assert!(h.direct_ref(BASE_PIN).is_err(), "dangling symbolic ref");
    assert_eq!(h.direct_ref(other).unwrap(), None);
}

#[test]
fn a_pin_in_use_is_never_replaced_or_removed() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let first = fx.head(&repo);
    let second = fx.commit(&repo, "next.txt", "next\n");
    let (_, h) = fed_harness(&fx, &repo);
    let pin = "refs/fusor/gate/s1/1";
    build(&fx, &h, "a", pin, &first);

    let root = tasks(&fx);
    let parent = root.path().to_path_buf();
    assert!(FreshBorrower::build(&h, &root, &parent.join("b"), pin, &second).is_err());
    assert!(!parent.join("b").exists());
    assert_eq!(fx.git_dir(h.path(), &["rev-parse", pin]), first.as_str());
    assert!(h.pin(pin, &second).is_err());
    assert_eq!(fx.git_dir(h.path(), &["rev-parse", pin]), first.as_str());
}

#[test]
fn a_repo_with_no_commits_is_refused() {
    let fx = Fixture::new();
    let repo = fx.root.join("empty");
    fx.git(&fx.root, &["init", "-q", repo.to_str().unwrap()]);
    match UserRepo::discover_with(&repo, UserEnv::isolated(&fx.home)) {
        Err(GitError::NoCommits(msg)) => assert!(msg.contains("no commits"), "{msg}"),
        other => panic!("expected NoCommits, got {other:?}"),
    }
}

#[test]
fn a_repo_whose_head_commit_is_missing_is_refused_and_not_called_empty() {
    let fx = Fixture::new();
    let repo = fx.root.join("damaged");
    fx.git(
        &fx.root,
        &["init", "-q", "-b", "main", repo.to_str().unwrap()],
    );
    fx.git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let sha = fx.git(&repo, &["rev-parse", "HEAD"]);
    std::fs::remove_file(repo.join(".git/objects").join(&sha[..2]).join(&sha[2..])).unwrap();
    // The same sentence as for an unborn branch, but not the variant whose advice is a
    // first commit.
    assert_refused(&fx, &repo, "has no commits yet; delegation needs a commit");
}

#[test]
fn a_bare_repository_is_refused_and_not_called_no_repository() {
    let fx = Fixture::new();
    let repo = fx.root.join("bare.git");
    fx.git(&fx.root, &["init", "-q", "--bare", repo.to_str().unwrap()]);
    assert_refused(&fx, &repo, "is not inside a git work tree");
    // A directory with no repository at or above it keeps the variant that advises `git init`.
    let plain = fx.root.join("plain");
    std::fs::create_dir(&plain).unwrap();
    match UserRepo::discover_with(&plain, UserEnv::isolated(&fx.home)) {
        Err(GitError::NotAWorkTree(_)) => {}
        other => panic!("expected NotAWorkTree, got {other:?}"),
    }
}

#[test]
fn a_directory_under_any_git_entry_is_refused_and_not_called_no_repository() {
    let fx = Fixture::new();
    // A dangling link, a file and an empty directory: each is a `.git` entry git stops at
    // or refuses, so `git init` is not the advice for a folder below it.
    for (name, make) in [
        (
            "link",
            &(|p: &Path| std::os::unix::fs::symlink("/nonexistent/x", p).unwrap())
                as &dyn Fn(&Path),
        ),
        ("file", &|p: &Path| {
            std::fs::write(p, "gitdir: /nonexistent/x\n").unwrap()
        }),
        ("dir", &|p: &Path| std::fs::create_dir(p).unwrap()),
    ] {
        let parent = fx.root.join(name);
        let sub = parent.join("a/sub");
        std::fs::create_dir_all(&sub).unwrap();
        make(&parent.join(".git"));
        assert_refused(&fx, &sub, "is not inside a git work tree");
    }
}

#[test]
fn user_env_keeps_the_users_git_config_variables() {
    const NAME: &str = "user_env_keeps_the_users_git_config_variables";
    if common::is_child() {
        let fx = Fixture::new();
        let repo = fx.user_repo("u");
        let paths = UserRepo::discover(&repo).unwrap().program_paths().unwrap();
        assert!(
            paths.contains(&("core.hookspath".into(), PathBuf::from(".cfghooks"))),
            "{paths:?}"
        );
        assert!(
            paths.contains(&("merge.m.driver".into(), PathBuf::from("tools/merge.sh"))),
            "{paths:?}"
        );
        return;
    }
    let fx = Fixture::new();
    let global = fx.root.join("dotfiles-gitconfig");
    fs::write(&global, "[core]\n\thooksPath = .cfghooks\n").unwrap();
    common::rerun_in_child(
        NAME,
        &[
            ("HOME", fx.home.clone().into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_CONFIG_GLOBAL", global.into()),
            ("GIT_CONFIG_COUNT", "1".into()),
            ("GIT_CONFIG_KEY_0", "merge.m.driver".into()),
            ("GIT_CONFIG_VALUE_0", "tools/merge.sh %A".into()),
        ],
    );
}

#[test]
fn ignore_sources_report_an_unreadable_config() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let user = fx.discover(&repo);
    fx.global_config("[core\n\texcludesFile = x\n");
    assert!(user.ignore_sources().is_err());
}

#[test]
fn a_borrower_is_refused_as_a_user_repo() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (user, h) = fed_harness(&fx, &repo);
    let b = build(&fx, &h, "t1", BASE_PIN, &user.head().unwrap());
    let inner = fx.discover(b.dir());
    match HarnessRepo::open_or_create(&fx.fusor, &inner) {
        Err(GitError::Refused(msg)) => assert!(msg.contains("borrows"), "{msg}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn program_paths_find_scripts_in_quotes_and_shell_punctuation() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    for (key, value) in [
        ("alias.a", "!sh -c 'python3 tools/a.py'"),
        ("alias.b", "!f() { ./tools/b.sh; }; f"),
        (
            "alias.d",
            "!\"$(git rev-parse --show-toplevel)/tools/d.sh\"",
        ),
        ("alias.e", "!bash -c \"node scripts/e.js --flag\""),
        ("filter.f.clean", "cd . && ./tools/f1.sh;tools/f2.sh|cat"),
        ("alias.g", "!`git rev-parse --show-toplevel`/tools/g.sh"),
        ("alias.h", "!echo hello; true"),
    ] {
        fx.git(&repo, &["config", key, value]);
    }
    let paths = fx.discover(&repo).program_paths().unwrap();
    for (key, path) in [
        ("alias.a", "tools/a.py"),
        ("alias.b", "tools/b.sh"),
        ("alias.d", "tools/d.sh"),
        ("alias.e", "scripts/e.js"),
        ("filter.f.clean", "tools/f1.sh"),
        ("filter.f.clean", "tools/f2.sh"),
        ("alias.g", "tools/g.sh"),
    ] {
        assert!(
            program_keys(&paths, key).contains(&PathBuf::from(path)),
            "{key} should flag {path}: {paths:?}"
        );
    }
    assert!(program_keys(&paths, "alias.h").is_empty(), "{paths:?}");
}

#[test]
fn a_relative_alternates_into_repos_is_refused() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (_, h) = fed_harness(&fx, &repo);
    let other = fx.user_repo("v");
    // git reads a relative line against `objects/`: v/.git/objects -> <root>.
    let name = h.path().file_name().unwrap().to_str().unwrap();
    fs::write(
        other.join(".git/objects/info/alternates"),
        format!("../../../fusor/repos/{name}/objects\n"),
    )
    .unwrap();
    fx.git(&other, &["fsck"]);
    let user = fx.discover(&other);
    match HarnessRepo::open_or_create(&fx.fusor, &user) {
        Err(GitError::Refused(msg)) => assert!(msg.contains("borrows"), "{msg}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn typed_operations_work_end_to_end() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let base = fx.head(&repo);
    let ours = fx.commit(&repo, "README.md", "ours\n");
    fx.git(&repo, &["checkout", "-q", "-b", "other", base.as_str()]);
    let theirs = fx.commit(&repo, "README.md", "theirs\n");
    fx.git(&repo, &["checkout", "-q", "-b", "side", base.as_str()]);
    let side = fx.commit(&repo, "side.txt", "side\n");
    fx.git(&repo, &["checkout", "-q", "main"]);
    let (_, h) = fed_harness(&fx, &repo);

    // update_ref: create-only, then compare-and-swap.
    let r = "refs/fusor/integration/s1";
    h.update_ref(r, &base, None).unwrap();
    assert!(h.update_ref(r, &ours, None).is_err());
    assert!(h.update_ref(r, &ours, Some(&theirs)).is_err());
    h.update_ref(r, &ours, Some(&base)).unwrap();
    assert_eq!(h.resolve(r).unwrap(), Some(ours.clone()));
    assert_eq!(h.resolve("refs/fusor/none").unwrap(), None);
    assert!(h.resolve("--all").is_err());
    assert!(h.update_ref("refs/heads/x", &base, None).is_err());

    // for_each_ref
    let refs = h.for_each_ref("refs/fusor/integration/").unwrap();
    assert_eq!(refs, vec![(r.to_owned(), ours.clone())]);
    assert!(h.for_each_ref("--format=x").is_err());

    // hash_blob and read_blob
    let blob = h.hash_blob(b"bytes\n").unwrap();
    assert_eq!(h.read_blob(&blob).unwrap(), b"bytes\n");
    assert_eq!(h.blob_size(&blob).unwrap(), 6);
    let empty = h.hash_blob(b"").unwrap();
    assert_eq!(h.blob_sizes(&[&blob, &empty]).unwrap(), [6, 0]);
    assert!(h.blob_sizes(&[&blob, &base]).is_err());

    // ls_tree_paths: only the named paths, taken literally; none named lists nothing.
    let named = h
        .ls_tree_paths(
            &ours,
            &[Path::new("README.md"), Path::new("*"), Path::new("nope")],
        )
        .unwrap();
    assert_eq!(
        named.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
        vec![PathBuf::from("README.md")]
    );
    // Pathspec magic is taken as a name too: without `--literal-pathspecs`, `:(top)` would
    // list README.md.
    for magic in ["R*", ":(top)README.md"] {
        assert!(
            h.ls_tree_paths(&ours, &[Path::new(magic)])
                .unwrap()
                .is_empty(),
            "{magic}"
        );
    }
    assert!(h.ls_tree_paths(&ours, &[]).unwrap().is_empty());

    // diff_tree
    let changes = h.diff_tree(&base, &ours).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, PathBuf::from("README.md"));
    assert_eq!(changes[0].status, 'M');

    // merge_tree: a clean merge and a conflict.
    let clean = h.merge_tree(&base, &ours, &side).unwrap();
    assert!(clean.conflicts.is_empty());
    let entries = h.ls_tree(&clean.tree).unwrap();
    assert!(entries.iter().any(|e| e.path == Path::new("side.txt")));
    let conflict = h.merge_tree(&base, &ours, &theirs).unwrap();
    assert_eq!(conflict.conflicts, vec![PathBuf::from("README.md")]);

    // commit_tree: unsigned, by the harness identity, with the given parents.
    let commit = h
        .commit_tree(&clean.tree, &[ours.clone(), side.clone()], "merge\n")
        .unwrap();
    let text = fx.git_dir(h.path(), &["cat-file", "commit", commit.as_str()]);
    assert!(text.contains(&format!("parent {ours}")) && text.contains(&format!("parent {side}")));
    assert!(text.contains("author Fusor <fusor@localhost>"), "{text}");
    assert!(!text.contains("gpgsig"), "{text}");

    // fast_import: a blob and a commit onto a harness ref.
    let stream = format!(
        "blob\nmark :1\ndata 6\noption\ncommit refs/fusor/capture/s1/t1\n\
         committer Fusor <fusor@localhost> 0 +0000\ndata <<END\noption git x=y\nEND\n\
         from {base}\nM 100644 :1 notes.txt\n\n"
    );
    h.fast_import(stream.as_bytes()).unwrap();
    let captured = h.resolve("refs/fusor/capture/s1/t1").unwrap().unwrap();
    let entries = h.ls_tree(&captured).unwrap();
    let notes = entries
        .iter()
        .find(|e| e.path == Path::new("notes.txt"))
        .unwrap();
    assert_eq!(h.read_blob(&notes.sha).unwrap(), b"option");
}

#[test]
fn fast_import_streams_cannot_set_options() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (_, h) = fed_harness(&fx, &repo);
    let out = fx.root.join("edges");
    for stream in [
        format!("option git export-pack-edges={}\n", out.display()),
        format!("feature export-marks={}\n", out.display()),
        format!(
            "blob\ndata 1\nx\noption git export-pack-edges={}\n",
            out.display()
        ),
        // A name a sidekick chose, unquoted, smuggling a line in.
        format!(
            "commit refs/fusor/capture/s1/t1\ncommitter A <a@b> 0 +0000\ndata 0\n\
             M 100644 inline x\noption git export-pack-edges={}\ndata 0\n",
            out.display()
        ),
        "blob\ndata 99\nshort\n".to_owned(),
        "blob\ndata <<END\nno end\n".to_owned(),
    ] {
        match h.fast_import(stream.as_bytes()) {
            Err(GitError::Refused(_)) => {}
            other => panic!("{stream:?} was not refused: {other:?}"),
        }
    }
    assert!(!out.exists());
}

#[test]
fn program_paths_find_python_modules_and_glued_options() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fs::create_dir_all(repo.join("tools/pkg")).unwrap();
    fs::write(repo.join("tools/clean.py"), "").unwrap();
    for (key, value) in [
        ("filter.m.clean", "python3 -m tools.clean"),
        ("filter.p.clean", "python3 -mtools.pkg --x"),
        ("filter.n.clean", "sh -c 'python3 -m tools.newmod'"),
        ("filter.i.clean", "python3 -Itools/inc x.py"),
    ] {
        fx.git(&repo, &["config", key, value]);
    }
    let paths = fx.discover(&repo).program_paths().unwrap();
    for (key, path) in [
        ("filter.m.clean", "tools/clean.py"),
        ("filter.p.clean", "tools/pkg"),
        // A module not in the base yet is flagged in both forms a result could add.
        ("filter.n.clean", "tools/newmod.py"),
        ("filter.n.clean", "tools/newmod"),
        ("filter.i.clean", "tools/inc"),
    ] {
        assert!(
            program_keys(&paths, key).contains(&PathBuf::from(path)),
            "{key} should flag {path}: {paths:?}"
        );
    }
}

#[test]
fn fast_import_writes_only_harness_refs() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let (_, h) = fed_harness(&fx, &repo);
    let refs_before = fx.refs(h.path());
    let head_before = fs::read(h.path().join("HEAD")).unwrap();
    for target in ["HEAD", "refs/heads/main", "refs/fusorx/y", "refs/tags/v1"] {
        for stream in [
            format!("commit {target}\ncommitter A <a@b> 0 +0000\ndata 0\n\n"),
            format!("reset {target}\n\n"),
            format!(
                "tag {target}\nfrom refs/fusor/user/heads/main\ntagger A <a@b> 0 +0000\ndata 0\n\n"
            ),
        ] {
            match h.fast_import(stream.as_bytes()) {
                Err(GitError::Refused(_)) => {}
                other => panic!("{stream:?} was not refused: {other:?}"),
            }
        }
    }
    assert_eq!(fx.refs(h.path()), refs_before);
    assert_eq!(fs::read(h.path().join("HEAD")).unwrap(), head_before);
}

#[test]
fn harness_repo_owns_objects_a_shared_user_clone_borrows() {
    let fx = Fixture::new();
    let third = fx.user_repo("third");
    let repo = fx.root.join("u");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--shared",
            third.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    assert!(repo.join(".git/objects/info/alternates").exists());
    let (user, h) = fed_harness(&fx, &repo);
    assert!(
        !h.path().join("objects/info/alternates").exists(),
        "the harness repo borrows objects"
    );
    let base = user.head().unwrap();
    build(&fx, &h, "t1", BASE_PIN, &base);

    // The third repo rewrites its history and prunes the objects the user repo borrowed.
    fx.git(&third, &["checkout", "-q", "--orphan", "fresh"]);
    fx.git(&third, &["commit", "-q", "-m", "rewrite"]);
    fx.git(&third, &["branch", "-D", "main"]);
    fx.git(&third, &["reflog", "expire", "--expire=now", "--all"]);
    fx.git(&third, &["gc", "-q", "--prune=now"]);
    let gone = fx.git_output(&third, &["cat-file", "-e", base.as_str()]);
    assert!(
        !gone.status.success(),
        "the third repo still holds the base"
    );

    fsck(&fx, h.path());
    let again = build(&fx, &h, "t2", "refs/fusor/base/s1/t2", &base);
    fsck(&fx, &again.dir().join(".git"));
    assert_eq!(
        fs::read_to_string(again.dir().join("README.md")).unwrap(),
        "hello\n"
    );
}

#[test]
fn program_paths_keep_script_names_holding_an_equals_sign() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    for (key, value) in [
        ("filter.e.clean", "python3 tools/clean=v2.py %f"),
        ("filter.q.clean", "sh -c 'python3 tools/q=1.py'"),
        ("filter.v.clean", "X=tools/var.sh sh -c run"),
    ] {
        fx.git(&repo, &["config", key, value]);
    }
    let paths = fx.discover(&repo).program_paths().unwrap();
    for (key, path) in [
        ("filter.e.clean", "tools/clean=v2.py"),
        ("filter.q.clean", "tools/q=1.py"),
        ("filter.v.clean", "tools/var.sh"),
    ] {
        assert!(
            program_keys(&paths, key).contains(&PathBuf::from(path)),
            "{key} should flag {path}: {paths:?}"
        );
    }
}

#[test]
fn low_disk_check_counts_borrowed_objects() {
    let fx = Fixture::new();
    let deep = fx.user_repo("deep");
    // 2 MiB of incompressible bytes, so the borrowed pack is that size.
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let noise: Vec<u8> = (0..2 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    fs::write(deep.join("noise.bin"), &noise).unwrap();
    fx.git(&deep, &["add", "noise.bin"]);
    fx.git(&deep, &["commit", "-q", "-m", "noise"]);
    fx.git(&deep, &["gc", "-q"]);
    // A chain: the user repo borrows from `third`, which borrows the noise from `deep`.
    let third = fx.root.join("third");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--shared",
            deep.to_str().unwrap(),
            third.to_str().unwrap(),
        ],
    );
    let repo = fx.root.join("u");
    fx.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--shared",
            third.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    let user = fx.discover(&repo);
    // Room for the user's own objects (none) plus the headroom, but not for what the clone
    // copies in from the third repo.
    let err =
        HarnessRepo::open_or_create_with_probe(&fx.fusor, &user, |_| Ok((1 << 30) + (1 << 20)))
            .unwrap_err();
    assert!(matches!(err, GitError::Refused(_)), "{err}");
    assert!(err.to_string().contains("borrowed"), "{err}");
}

#[test]
fn feed_copies_info_attributes_and_check_attr_reads_them_at_a_harness_commit() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    fs::write(repo.join(".gitattributes"), "*.lock filter=git-crypt\n").unwrap();
    fx.git(&repo, &["add", "-A"]);
    fx.git(&repo, &["commit", "-q", "-m", "attrs"]);
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::write(repo.join(".git/info/attributes"), "*.enc filter=age\n").unwrap();
    let (user, h) = fed_harness(&fx, &repo);
    assert_eq!(
        fs::read_to_string(h.path().join("info/attributes")).unwrap(),
        "*.enc filter=age\n"
    );
    let head = fx.head(&repo);
    let paths = [
        PathBuf::from("a.enc"),
        PathBuf::from("b.lock"),
        PathBuf::from("c.txt"),
    ];
    let found = h.conversion_attrs(&user, &paths, &head).unwrap();
    assert_eq!(
        found.get(Path::new("a.enc")).map(String::as_str),
        Some("filter=age")
    );
    assert_eq!(
        found.get(Path::new("b.lock")).map(String::as_str),
        Some("filter=git-crypt")
    );
    assert!(!found.contains_key(Path::new("c.txt")));
    let mut c = h.conversion_checker(&user, &head).unwrap();
    assert_eq!(
        c.check(Path::new("new.enc")).unwrap().as_deref(),
        Some("filter=age")
    );
    assert_eq!(c.check(Path::new("new.txt")).unwrap(), None);
}

#[test]
fn the_global_attributes_file_ranks_below_the_repos_gitattributes() {
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    // The user's global attributes file, git's default location under the fixture HOME.
    fs::create_dir_all(fx.home.join(".config/git")).unwrap();
    fs::write(
        fx.home.join(".config/git/attributes"),
        "*.secret -filter\n*.age filter=age\n",
    )
    .unwrap();
    fs::write(repo.join(".gitattributes"), "*.secret filter=git-crypt\n").unwrap();
    fx.git(&repo, &["add", "-A"]);
    fx.git(&repo, &["commit", "-q", "-m", "attrs"]);
    let (user, h) = fed_harness(&fx, &repo);
    let head = fx.head(&repo);
    let paths = [PathBuf::from("a.secret"), PathBuf::from("b.age")];
    let found = h.conversion_attrs(&user, &paths, &head).unwrap();
    // The repo's .gitattributes outranks the global file, as in git.
    assert_eq!(
        found.get(Path::new("a.secret")).map(String::as_str),
        Some("filter=git-crypt")
    );
    // Where the repo says nothing, the global file still applies.
    assert_eq!(
        found.get(Path::new("b.age")).map(String::as_str),
        Some("filter=age")
    );
    let mut c = h.conversion_checker(&user, &head).unwrap();
    assert_eq!(
        c.check(Path::new("new.secret")).unwrap().as_deref(),
        Some("filter=git-crypt")
    );
    assert_eq!(
        c.check(Path::new("new.age")).unwrap().as_deref(),
        Some("filter=age")
    );
}

#[test]
fn each_worktree_keeps_its_own_global_attributes() {
    // Linked worktrees share one harness repo but may each set core.attributesFile; feeding
    // one must not change another's rules (Greptile PRRT_kwDOVnmkic63BZ-W).
    let fx = Fixture::new();
    let repo = fx.user_repo("u");
    let wt = fx.root.join("u-wt");
    fx.git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    fx.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    fs::create_dir_all(fx.home.join(".config/git")).unwrap();
    fs::write(fx.home.join(".config/git/attributes"), "*.a filter=ay\n").unwrap();
    let b_attrs = fx.root.join("b-attributes");
    fs::write(&b_attrs, "*.b filter=bee\n").unwrap();
    fx.git(
        &wt,
        &[
            "config",
            "--worktree",
            "core.attributesFile",
            b_attrs.to_str().unwrap(),
        ],
    );
    let a = fx.discover(&repo);
    let b = fx.discover(&wt);
    let h = harness(&fx, &a);
    {
        let lock = LandingLock::for_tests(&fx.fusor, &a).unwrap();
        h.feed(&a, &lock).unwrap();
    }
    {
        let lock = LandingLock::for_tests(&fx.fusor, &b).unwrap();
        h.feed(&b, &lock).unwrap();
    }
    let head = fx.head(&repo);
    let paths = [PathBuf::from("x.a"), PathBuf::from("x.b")];
    let for_a = h.conversion_attrs(&a, &paths, &head).unwrap();
    assert_eq!(
        for_a.get(Path::new("x.a")).map(String::as_str),
        Some("filter=ay")
    );
    assert!(!for_a.contains_key(Path::new("x.b")), "{for_a:?}");
    let for_b = h.conversion_attrs(&b, &paths, &head).unwrap();
    assert_eq!(
        for_b.get(Path::new("x.b")).map(String::as_str),
        Some("filter=bee")
    );
    assert!(!for_b.contains_key(Path::new("x.a")), "{for_b:?}");
    let mut c = h.conversion_checker(&a, &head).unwrap();
    assert_eq!(
        c.check(Path::new("new.a")).unwrap().as_deref(),
        Some("filter=ay")
    );
    assert_eq!(c.check(Path::new("new.b")).unwrap(), None);
}
