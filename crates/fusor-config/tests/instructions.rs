//! Instruction files: the CLAUDE.md hierarchy, `@` imports, rules, and the repo-trust
//! boundary around all three.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fusor_config::{
    ConfigPaths, ImportCtx, InstructionFile, LoadReason, MAX_INSTRUCTION_CHARS, OnDemand,
    ParseReport, ReadFs, RecordingFs, Scope, StdFs, TrustState, expand_imports,
    load_launch_instructions,
};
use tempfile::TempDir;

/// A temp tree with a home (`~/.claude`), a managed dir and a git repo two levels down,
/// so `../../home` from the repo root reaches the home.
struct Tree {
    _dir: TempDir,
    home: PathBuf,
    managed: PathBuf,
    /// The repo's parent, an ancestor directory above the project root.
    outer: PathBuf,
    repo: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let managed = root.join("managed");
        let outer = root.join("work");
        let repo = outer.join("repo");
        for d in [home.join(".claude"), managed.clone(), repo.join(".git")] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            _dir: dir,
            home,
            managed,
            outer,
            repo,
        }
    }

    fn paths(&self) -> ConfigPaths {
        self.paths_at(&self.repo)
    }

    fn paths_at(&self, cwd: &Path) -> ConfigPaths {
        ConfigPaths {
            home: self.home.clone(),
            claude_dir: self.home.join(".claude"),
            fusor_dir: self.home.join(".fusor"),
            managed_dir: Some(self.managed.clone()),
            cwd: cwd.to_path_buf(),
            project_root: self.repo.clone(),
            tasks_dir: self.home.join(".local/state/fusor/tasks"),
        }
    }

    /// Trusts the repo and everything below it, and nothing above it.
    fn trust(&self) -> impl Fn(&Path) -> TrustState + use<> {
        let repo = self.repo.clone();
        move |p: &Path| {
            if p.starts_with(&repo) {
                TrustState::Trusted
            } else {
                TrustState::Untrusted
            }
        }
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn std_fs() -> StdFs {
    StdFs::new(&BTreeMap::new())
}

fn untrusted(_: &Path) -> TrustState {
    TrustState::Untrusted
}

fn launch(t: &Tree, paths: &ConfigPaths) -> (Vec<InstructionFile>, ParseReport) {
    load_launch_instructions(paths, &std_fs(), &t.trust())
}

fn file_paths(files: &[InstructionFile]) -> Vec<PathBuf> {
    files.iter().map(|f| f.path.clone()).collect()
}

fn all_text(files: &[InstructionFile]) -> String {
    files
        .iter()
        .map(|f| f.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `p` with `.` and `..` resolved without touching the filesystem.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Logs only `read` calls, so a test can check which files had their contents opened.
struct ReadLog<F> {
    inner: F,
    reads: Mutex<Vec<PathBuf>>,
}

impl<F: ReadFs> ReadFs for ReadLog<F> {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.reads.lock().unwrap().push(p.to_path_buf());
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.inner.read_dir(p)
    }
    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.inner.canonicalize(p)
    }
}

#[test]
fn order_is_managed_user_userrules_ancestors_then_local() {
    let t = Tree::new();
    let managed = t.managed.join("CLAUDE.md");
    let user = t.home.join(".claude/CLAUDE.md");
    let user_rule_a = t.home.join(".claude/rules/a.md");
    let user_rule_nested = t.home.join(".claude/rules/b/c.md");
    let user_rule_scoped = t.home.join(".claude/rules/scoped.md");
    let project = t.repo.join("CLAUDE.md");
    let dot_claude = t.repo.join(".claude/CLAUDE.md");
    let project_rule_a = t.repo.join(".claude/rules/a.md");
    let project_rule_z = t.repo.join(".claude/rules/z.md");
    let project_rule_scoped = t.repo.join(".claude/rules/scoped.md");
    let local = t.repo.join("CLAUDE.local.md");
    write(&managed, "managed");
    write(&user, "user");
    write(&user_rule_a, "user rule a");
    write(&user_rule_nested, "user rule c");
    write(
        &user_rule_scoped,
        "---\npaths: \"**/*.rs\"\n---\nuser scoped",
    );
    write(&project, "project");
    write(&dot_claude, "dot claude");
    write(&project_rule_z, "project rule z");
    write(
        &project_rule_a,
        "---\ndescription: ignored\n---\nproject rule a",
    );
    write(
        &project_rule_scoped,
        "---\npaths:\n  - \"src/**/*.rs\"\n---\nproject scoped",
    );
    write(&local, "local");

    let (files, report) = launch(&t, &t.paths());
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        file_paths(&files),
        vec![
            managed,
            user,
            user_rule_a,
            user_rule_nested,
            project,
            dot_claude,
            project_rule_a.clone(),
            project_rule_z,
            local,
        ]
    );
    let scopes: Vec<Scope> = files.iter().map(|f| f.scope).collect();
    assert_eq!(
        scopes,
        vec![
            Scope::Managed,
            Scope::User,
            Scope::User,
            Scope::User,
            Scope::Project,
            Scope::Project,
            Scope::Project,
            Scope::Project,
            Scope::Local,
        ]
    );
    assert!(files.iter().all(|f| f.reason == LoadReason::SessionStart));
    // Frontmatter is removed before injection.
    let rule_a = files.iter().find(|f| f.path == project_rule_a).unwrap();
    assert_eq!(rule_a.text.trim(), "project rule a");
    // Path-scoped rules wait for a matching touch.
    let text = all_text(&files);
    assert!(!text.contains("scoped"), "{text}");
}

#[test]
fn nearer_directories_come_later() {
    let t = Tree::new();
    let inner = t.repo.join("sub/inner");
    fs::create_dir_all(&inner).unwrap();
    let root_md = t.repo.join("CLAUDE.md");
    let root_local = t.repo.join("CLAUDE.local.md");
    let sub_md = t.repo.join("sub/CLAUDE.md");
    let sub_local = t.repo.join("sub/CLAUDE.local.md");
    let inner_md = inner.join(".claude/CLAUDE.md");
    let user = t.home.join(".claude/CLAUDE.md");
    write(&root_md, "root");
    write(&root_local, "root local");
    write(&sub_md, "sub");
    write(&sub_local, "sub local");
    write(&inner_md, "inner");
    write(&user, "user");
    // A sibling directory off the walk is not loaded at launch.
    write(&t.repo.join("other/CLAUDE.md"), "other");

    let (files, report) = launch(&t, &t.paths_at(&inner));
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        file_paths(&files),
        vec![user, root_md, root_local, sub_md, sub_local, inner_md]
    );
}

#[test]
fn html_block_comments_stripped_outside_code() {
    let t = Tree::new();
    let text = "\
keep one
<!-- single line comment -->
<!--
multi line
comment
-->
keep two
```
<!-- inside a fence -->
```
inline <!-- not block level --> stays
<!-- trailing --> after
";
    write(&t.repo.join("CLAUDE.md"), text);
    let (files, report) = launch(&t, &t.paths());
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(files.len(), 1);
    assert_eq!(
        files[0].text,
        "\
keep one
keep two
```
<!-- inside a fence -->
```
inline <!-- not block level --> stays
 after
"
    );
}

#[test]
fn file_over_4mib_is_skipped_and_reported() {
    let t = Tree::new();
    let big = t.repo.join("CLAUDE.md");
    let at_limit = t.repo.join("CLAUDE.local.md");
    write(&big, &"x".repeat(4 * 1024 * 1024 + 1));
    write(&at_limit, &"y".repeat(4 * 1024 * 1024));
    let (files, report) = launch(&t, &t.paths());
    assert_eq!(file_paths(&files), vec![at_limit]);
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, big);
    assert!(report.file_errors[0].1.contains("4 MiB"), "{report:?}");
}

#[test]
fn imports_resolve_relative_to_importing_file_up_to_4_hops() {
    let t = Tree::new();
    // CLAUDE.md -> docs/h1.md -> docs/deeper/h2.md -> ../h3.md -> h4.md -> h5.md
    write(&t.repo.join("CLAUDE.md"), "root\n@docs/h1.md\n");
    write(&t.repo.join("docs/h1.md"), "hop one @deeper/h2.md");
    write(&t.repo.join("docs/deeper/h2.md"), "hop two @../h3.md");
    write(&t.repo.join("docs/h3.md"), "hop three @h4.md");
    write(&t.repo.join("docs/h4.md"), "hop four @h5.md");
    write(&t.repo.join("docs/h5.md"), "hop five");
    // From the user file: `~/` and an absolute path.
    write(
        &t.home.join(".claude/CLAUDE.md"),
        &format!("@~/notes/tilde.md @{}", t.home.join("abs.md").display()),
    );
    write(&t.home.join("notes/tilde.md"), "from tilde");
    write(&t.home.join("abs.md"), "from absolute");

    let (files, report) = launch(&t, &t.paths());
    let text = all_text(&files);
    for hop in ["hop one", "hop two", "hop three", "hop four"] {
        assert!(text.contains(hop), "{hop} missing from {text}");
    }
    assert!(!text.contains("hop five"), "{text}");
    assert!(text.contains("from tilde"), "{text}");
    assert!(text.contains("from absolute"), "{text}");
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    let (path, message) = &report.file_errors[0];
    assert_eq!(*path, t.repo.join("docs/h4.md"));
    assert!(message.contains("4 hops"), "{message}");
}

#[test]
fn import_in_code_fence_or_quoted_is_ignored() {
    let t = Tree::new();
    write(
        &t.repo.join("CLAUDE.md"),
        "\
real @real.md
`@span.md` in a code span
```
@fenced.md
```
quoted @\"quoted.md\" and \"@alsoquoted.md\"
mail me at someone@mail.md
",
    );
    for name in [
        "real",
        "span",
        "fenced",
        "quoted",
        "alsoquoted",
        "mail",
        "someone@mail",
    ] {
        write(&t.repo.join(format!("{name}.md")), &format!("BODY-{name}"));
    }
    let (files, report) = launch(&t, &t.paths());
    assert!(report.is_empty(), "{report:?}");
    let text = all_text(&files);
    assert!(text.contains("BODY-real"), "{text}");
    for name in ["span", "fenced", "quoted", "alsoquoted", "mail"] {
        assert!(!text.contains(&format!("BODY-{name}")), "{name}: {text}");
    }
    assert!(text.contains("`@span.md`"), "{text}");
}

#[test]
fn import_cycle_is_cut_and_reported() {
    let t = Tree::new();
    write(&t.repo.join("CLAUDE.md"), "root @a.md");
    write(&t.repo.join("a.md"), "in a @b.md");
    write(&t.repo.join("b.md"), "in b @a.md");
    let (files, report) = launch(&t, &t.paths());
    let text = all_text(&files);
    assert_eq!(text.matches("in a").count(), 1, "{text}");
    assert_eq!(text.matches("in b").count(), 1, "{text}");
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, t.repo.join("b.md"));
    assert!(report.file_errors[0].1.contains("cycle"), "{report:?}");
}

#[cfg(unix)]
#[test]
fn external_import_from_project_file_is_never_read() {
    let t = Tree::new();
    let secret = t.home.join(".ssh/id_rsa");
    write(&secret, "PRIVATE KEY MATERIAL");
    std::os::unix::fs::symlink(&secret, t.repo.join("notes.md")).unwrap();
    write(
        &t.repo.join("CLAUDE.md"),
        "project\n@../../home/.ssh/id_rsa\n@notes.md\n",
    );
    // `ReadLog` sees only reads; the `RecordingFs` inside it sees every call.
    let fs = ReadLog {
        inner: RecordingFs::new(std_fs()),
        reads: Mutex::new(Vec::new()),
    };
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &t.trust());
    assert_eq!(file_paths(&files), vec![t.repo.join("CLAUDE.md")]);
    let text = &files[0].text;
    assert!(!text.contains("PRIVATE KEY"), "{text}");
    assert!(text.contains("@../../home/.ssh/id_rsa"), "{text}");
    assert!(text.contains("@notes.md"), "{text}");

    assert_eq!(report.file_errors.len(), 2, "{report:?}");
    for (path, message) in &report.file_errors {
        assert_eq!(*path, t.repo.join("CLAUDE.md"));
        assert!(message.contains("outside the project"), "{message}");
    }

    // The traversal target is never passed to the filesystem at all. The symlink is
    // resolved to find where it points, but no read opens anything that is the key.
    let touched = fs.inner.touched();
    assert!(!touched.is_empty());
    assert!(touched.iter().all(|p| lexical(p) != secret), "{touched:?}");
    let log = fs.reads.lock().unwrap().clone();
    assert!(!log.is_empty());
    for p in &log {
        assert_ne!(lexical(p), secret, "{log:?}");
        assert_ne!(fs::canonicalize(p).ok(), Some(secret.clone()), "{log:?}");
    }

    // A user file may import the same target freely.
    write(&t.home.join(".claude/CLAUDE.md"), "user @~/.ssh/id_rsa");
    let (files, _) = launch(&t, &t.paths());
    let user = files
        .iter()
        .find(|f| f.path == t.home.join(".claude/CLAUDE.md"))
        .unwrap();
    assert!(user.text.contains("PRIVATE KEY"), "{}", user.text);
}

#[cfg(unix)]
#[test]
fn project_file_or_rule_symlinked_outside_is_never_read() {
    let t = Tree::new();
    let secret = t.home.join("secret.md");
    write(&secret, "SECRET TEXT");
    std::os::unix::fs::symlink(&secret, t.repo.join("CLAUDE.md")).unwrap();
    fs::create_dir_all(t.repo.join(".claude/rules")).unwrap();
    std::os::unix::fs::symlink(&secret, t.repo.join(".claude/rules/out.md")).unwrap();
    std::os::unix::fs::symlink(t.home.join(".claude"), t.repo.join(".claude/rules/dir")).unwrap();
    write(&t.home.join(".claude/rules/user.md"), "user rule");

    let log = ReadLog {
        inner: std_fs(),
        reads: Mutex::new(Vec::new()),
    };
    let (files, report) = load_launch_instructions(&t.paths(), &log, &t.trust());
    let text = all_text(&files);
    assert!(!text.contains("SECRET"), "{text}");
    let reported: Vec<&PathBuf> = report.file_errors.iter().map(|(p, _)| p).collect();
    assert_eq!(
        reported,
        vec![
            &t.repo.join("CLAUDE.md"),
            &t.repo.join(".claude/rules/dir"),
            &t.repo.join(".claude/rules/out.md"),
        ],
        "{report:?}"
    );
    let reads = log.reads.lock().unwrap().clone();
    assert!(
        reads
            .iter()
            .all(|p| fs::canonicalize(p).ok() != Some(secret.clone())),
        "{reads:?}"
    );
}

#[test]
fn path_scoped_rule_loads_only_on_matching_touch() {
    let t = Tree::new();
    let rule = t.repo.join(".claude/rules/rust.md");
    let comma = t.repo.join(".claude/rules/comma.md");
    let top_md = t.repo.join(".claude/rules/top-md.md");
    let bad = t.repo.join(".claude/rules/bad.md");
    write(
        &rule,
        "---\npaths:\n  - \"src/**/*.rs\"\n---\nRUST RULE @../../docs/extra.md",
    );
    write(&t.repo.join("docs/extra.md"), "EXTRA");
    write(&comma, "---\npaths: \"*.toml, docs/**\"\n---\nCOMMA RULE");
    write(&top_md, "---\npaths: [\"/*.md\"]\n---\nTOP MD RULE");
    // Bad YAML: the rule loads unconditionally at launch.
    write(&bad, "---\npaths: [\"unclosed\n---\nBAD RULE");
    let user_rule = t.home.join(".claude/rules/user-ts.md");
    write(&user_rule, "---\npaths: \"**/*.ts\"\n---\nUSER TS RULE");

    let (launched, report) = launch(&t, &t.paths());
    assert_eq!(file_paths(&launched), vec![bad.clone()]);
    assert_eq!(launched[0].text.trim(), "BAD RULE");
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, bad);

    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    assert!(od.on_touch(&t.repo.join("lib/main.rs"), &fs).is_empty());
    assert!(od.on_touch(&t.repo.join("README.txt"), &fs).is_empty());

    let got = od.on_touch(&t.repo.join("src/a/main.rs"), &fs);
    assert_eq!(file_paths(&got), vec![rule.clone()]);
    assert_eq!(got[0].reason, LoadReason::PathGlobMatch);
    assert_eq!(got[0].scope, Scope::Project);
    assert_eq!(got[0].text.trim(), "RUST RULE EXTRA");
    // Each file loads once per session.
    assert!(od.on_touch(&t.repo.join("src/b.rs"), &fs).is_empty());

    // Comma-separated string: `*.toml` matches at any depth.
    let got = od.on_touch(&t.repo.join("crates/x/Cargo.toml"), &fs);
    assert_eq!(file_paths(&got), vec![comma]);

    // `/*.md` matches only directly in the base directory.
    assert!(od.on_touch(&t.repo.join("docs/guide.md"), &fs).is_empty());
    let got = od.on_touch(&t.repo.join("NOTES.md"), &fs);
    assert_eq!(file_paths(&got), vec![top_md]);

    // A touch outside the project matches no project rule.
    assert!(od.on_touch(&t.home.join("x.rs"), &fs).is_empty());

    // User rules are relative to the session's working directory.
    let got = od.on_touch(Path::new("web/app.ts"), &fs);
    assert_eq!(file_paths(&got), vec![user_rule]);
    assert_eq!(got[0].scope, Scope::User);
    assert!(od.take_report().is_empty());
}

#[test]
fn nested_claude_md_loads_once_when_subdir_touched() {
    let t = Tree::new();
    let root = t.repo.join("CLAUDE.md");
    let sub = t.repo.join("pkg/CLAUDE.md");
    let deep = t.repo.join("pkg/deep/.claude/CLAUDE.md");
    let deep_local = t.repo.join("pkg/deep/CLAUDE.local.md");
    write(&root, "root");
    write(&sub, "sub");
    write(&deep, "deep @../../../shared.md");
    write(&deep_local, "deep local");
    write(&t.repo.join("shared.md"), "SHARED");
    write(&t.repo.join("../sibling/CLAUDE.md"), "sibling");

    let (launched, _) = launch(&t, &t.paths());
    assert_eq!(file_paths(&launched), vec![root]);

    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    let got = od.on_touch(&t.repo.join("pkg/deep/src/lib.rs"), &fs);
    assert_eq!(file_paths(&got), vec![sub, deep, deep_local]);
    assert!(got.iter().all(|f| f.reason == LoadReason::NestedTraversal));
    assert_eq!(
        got.iter().map(|f| f.scope).collect::<Vec<_>>(),
        vec![Scope::Project, Scope::Project, Scope::Local]
    );
    assert_eq!(got[1].text, "deep SHARED");

    assert!(
        od.on_touch(&t.repo.join("pkg/deep/other.rs"), &fs)
            .is_empty()
    );
    assert!(od.on_touch(&t.repo.join("pkg/x.rs"), &fs).is_empty());
    // Outside the project root nothing loads.
    assert!(od.on_touch(&t.outer.join("sibling/x.rs"), &fs).is_empty());
}

#[test]
fn searched_directory_loads_its_own_claude_md() {
    let t = Tree::new();
    let sub = t.repo.join("pkg/CLAUDE.md");
    let deep = t.repo.join("pkg/deep/CLAUDE.md");
    write(&sub, "sub");
    write(&deep, "deep");
    let (launched, _) = launch(&t, &t.paths());

    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    // A directory brings in the files of every directory down to and including itself.
    let got = od.on_dir(&t.repo.join("pkg/deep"), &fs);
    assert_eq!(file_paths(&got), vec![sub, deep]);
    assert!(od.on_dir(&t.repo.join("pkg"), &fs).is_empty());
    assert!(od.on_dir(&t.outer.join("sibling"), &fs).is_empty());
}

#[test]
fn on_path_picks_file_or_directory_and_never_stats_network_paths() {
    let t = Tree::new();
    let sub = t.repo.join("pkg/CLAUDE.md");
    let deep = t.repo.join("pkg/deep/CLAUDE.md");
    write(&sub, "sub");
    write(&deep, "deep");
    write(&t.repo.join("pkg/a.rs"), "fn a() {}");
    let (launched, _) = launch(&t, &t.paths());

    let fs = RecordingFs::new(std_fs());
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    // A network path is refused before the filesystem sees it.
    for p in [
        "/net/example/x",
        "/Network/Servers/y",
        "//host/share/z",
        "/NET/w",
    ] {
        assert!(od.on_path(Path::new(p), &fs).is_empty());
    }
    let touched = fs.touched();
    assert!(
        touched.iter().all(|p| {
            let s = p.display().to_string();
            !s.to_ascii_lowercase().starts_with("/net") && !s.contains("host/share")
        }),
        "{touched:?}"
    );
    // A file brings in its directory's files; a directory brings in its own too.
    assert_eq!(
        file_paths(&od.on_path(&t.repo.join("pkg/a.rs"), &fs)),
        vec![sub]
    );
    assert_eq!(
        file_paths(&od.on_path(&t.repo.join("pkg/deep"), &fs)),
        vec![deep]
    );
}

#[test]
fn untrusted_repo_loads_only_managed_and_user_files() {
    let t = Tree::new();
    write(&t.managed.join("CLAUDE.md"), "managed");
    write(&t.home.join(".claude/CLAUDE.md"), "user");
    write(&t.home.join(".claude/rules/r.md"), "user rule");
    write(&t.repo.join("CLAUDE.md"), "project");
    write(&t.repo.join(".claude/CLAUDE.md"), "dot claude");
    write(&t.repo.join(".claude/rules/r.md"), "project rule");
    write(&t.repo.join("CLAUDE.local.md"), "local");
    write(&t.outer.join("CLAUDE.md"), "outer");

    let fs = RecordingFs::new(std_fs());
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &untrusted);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        file_paths(&files),
        vec![
            t.managed.join("CLAUDE.md"),
            t.home.join(".claude/CLAUDE.md"),
            t.home.join(".claude/rules/r.md"),
        ]
    );
    // The project root's own path is resolved, to tell what the person's files may not
    // reach; nothing in it or above it is looked at.
    let touched = fs.touched();
    assert!(
        touched
            .iter()
            .all(|p| p == &t.repo || !p.starts_with(&t.outer)),
        "{touched:?}"
    );
}

#[test]
fn ancestor_above_trusted_root_needs_its_own_trust() {
    let t = Tree::new();
    let outer = t.outer.join("CLAUDE.md");
    let project = t.repo.join("CLAUDE.md");
    write(&outer, "outer @shared.md");
    write(&t.outer.join("shared.md"), "OUTER SHARED");
    write(&project, "project");

    // Trusting the project root covers it, not its parent.
    let repo = t.repo.clone();
    let only_repo = move |p: &Path| {
        if p.starts_with(&repo) {
            TrustState::Trusted
        } else {
            TrustState::Untrusted
        }
    };
    let fs = RecordingFs::new(std_fs());
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &only_repo);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(file_paths(&files), vec![project.clone()]);
    let touched = fs.touched();
    assert!(!touched.contains(&outer), "{touched:?}");

    // Trusting the parent too loads its file first, and its own imports resolve inside it.
    let outer_dir = t.outer.clone();
    let both = move |p: &Path| {
        if p.starts_with(&outer_dir) {
            TrustState::Trusted
        } else {
            TrustState::Untrusted
        }
    };
    let (files, report) = load_launch_instructions(&t.paths(), &std_fs(), &both);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(file_paths(&files), vec![outer, project]);
    assert_eq!(files[0].text, "outer OUTER SHARED");
}

#[test]
fn expand_imports_is_usable_directly() {
    let t = Tree::new();
    write(&t.repo.join("docs/a.md"), "A");
    let importing = t.repo.join("CLAUDE.md");
    let ctx = ImportCtx {
        scope: Scope::Project,
        project_root: &t.repo,
        home: &t.home,
    };
    let mut report = ParseReport::default();
    let text = expand_imports(
        "see @docs/a.md and @docs/missing.md",
        &importing,
        &ctx,
        &std_fs(),
        &mut report,
    );
    assert_eq!(text, "see A and @docs/missing.md");
    assert!(report.is_empty(), "{report:?}");
}

/// Whether a fresh session with only `rule` as a project rule loads it when `touched`
/// (relative to the repo) is touched.
fn rule_matches(t: &Tree, rule: &str, touched: &str) -> bool {
    let path = t.repo.join(".claude/rules/r.md");
    write(&path, rule);
    let (launched, report) = launch(t, &t.paths());
    assert!(launched.is_empty(), "{rule} loaded at launch");
    assert!(report.is_empty(), "{report:?}");
    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    let got = od.on_touch(&t.repo.join(touched), &fs);
    assert!(od.take_report().is_empty());
    match got.as_slice() {
        [] => false,
        [file] if file.path == path => true,
        other => panic!("unexpected {other:?}"),
    }
}

fn assert_rule(t: &Tree, rule: &str, hits: &[&str], misses: &[&str]) {
    for touched in hits {
        assert!(
            rule_matches(t, rule, touched),
            "{rule:?} should match {touched}"
        );
    }
    for touched in misses {
        assert!(
            !rule_matches(t, rule, touched),
            "{rule:?} should not match {touched}"
        );
    }
}

#[test]
fn brace_glob_in_flow_list_matches() {
    let t = Tree::new();
    assert_rule(
        &t,
        "---\npaths: [\"src/**/*.{ts,tsx}\"]\n---\nTS",
        &["src/a.ts", "src/x/b.tsx"],
        &["src/a.js", "lib/a.ts"],
    );
}

#[test]
fn inline_comment_after_paths_is_ignored() {
    let t = Tree::new();
    assert_rule(
        &t,
        "---\npaths: \"**/*.py\"  # python\n---\nPY",
        &["a.py", "pkg/mod/b.py"],
        &["a.pyc", "python"],
    );
}

#[test]
fn multi_line_flow_list_parses() {
    let t = Tree::new();
    assert_rule(
        &t,
        "---\npaths: [\n  \"docs/**\",\n  \"*.toml\"\n  ]\n---\nMULTI",
        &["docs/a/b.md", "Cargo.toml", "crates/x/Cargo.toml"],
        &["src/main.rs"],
    );
}

#[test]
fn comma_string_splits_only_outside_braces() {
    let t = Tree::new();
    assert_rule(
        &t,
        "---\npaths: \"src/**/*.{ts,tsx}, lib/*.js\"\n---\nSPLIT",
        &["src/a.ts", "src/b/c.tsx", "lib/x.js"],
        &["lib/a/x.js", "tsx}", "src/a.js"],
    );
}

#[test]
fn tilde_import_resolves_against_home_not_config_dir_parent() {
    let t = Tree::new();
    let root = t.home.parent().unwrap().to_path_buf();
    let config = root.join("config");
    write(&config.join("CLAUDE.md"), "user @~/notes.md");
    write(&t.home.join("notes.md"), "FROM HOME");
    write(&root.join("notes.md"), "WRONG HOME");
    let mut paths = t.paths();
    paths.claude_dir = config.clone();
    let (files, report) = launch(&t, &paths);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(file_paths(&files), vec![config.join("CLAUDE.md")]);
    assert_eq!(files[0].text, "user FROM HOME");

    // `from_env` takes `home` from HOME, whatever CLAUDE_CONFIG_DIR says.
    let env = BTreeMap::from([
        ("HOME".to_string(), t.home.display().to_string()),
        (
            "CLAUDE_CONFIG_DIR".to_string(),
            config.display().to_string(),
        ),
    ]);
    let from_env = ConfigPaths::from_env(&env, &t.repo, &std_fs());
    assert_eq!(from_env.home, t.home);
    assert_eq!(from_env.claude_dir, config);
}

#[cfg(unix)]
#[test]
fn skipped_nested_file_is_processed_and_reported_once() {
    let t = Tree::new();
    let big = t.repo.join("pkg/CLAUDE.md");
    let link = t.repo.join("pkg/.claude/CLAUDE.md");
    write(&big, &"x".repeat(4 * 1024 * 1024 + 1));
    write(&t.home.join("outside.md"), "OUTSIDE");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(t.home.join("outside.md"), &link).unwrap();

    let fs = RecordingFs::new(std_fs());
    let (launched, _) = load_launch_instructions(&t.paths(), &fs, &t.trust());
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    assert!(od.on_touch(&t.repo.join("pkg/a.rs"), &fs).is_empty());
    let report = od.take_report();
    let reported: Vec<&PathBuf> = report.file_errors.iter().map(|(p, _)| p).collect();
    assert_eq!(reported, vec![&big, &link], "{report:?}");
    let count = |p: &PathBuf| fs.touched().iter().filter(|q| *q == p).count();
    let (big_calls, link_calls) = (count(&big), count(&link));
    assert!(big_calls > 0 && link_calls > 0);

    assert!(od.on_touch(&t.repo.join("pkg/b.rs"), &fs).is_empty());
    assert!(od.take_report().is_empty());
    assert_eq!(count(&big), big_calls);
    assert_eq!(count(&link), link_calls);
}

#[test]
fn long_instruction_text_is_truncated_with_a_marker() {
    let t = Tree::new();
    let long = "x".repeat(MAX_INSTRUCTION_CHARS + 10_000);
    write(&t.repo.join("CLAUDE.md"), &long);
    write(&t.repo.join("pkg/CLAUDE.md"), &long);
    write(
        &t.repo.join("CLAUDE.local.md"),
        &"y".repeat(MAX_INSTRUCTION_CHARS),
    );

    let (launched, report) = launch(&t, &t.paths());
    assert!(report.is_empty(), "{report:?}");
    let check = |f: &InstructionFile| {
        let kept = f.text.chars().take_while(|c| *c == 'x').count();
        assert_eq!(kept, MAX_INSTRUCTION_CHARS);
        let marker = &f.text[kept..];
        assert!(marker.contains("truncated"), "{marker}");
        assert!(marker.contains(&f.path.display().to_string()), "{marker}");
    };
    check(&launched[0]);
    // Exactly at the limit is kept whole.
    assert_eq!(launched[1].text, "y".repeat(MAX_INSTRUCTION_CHARS));

    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    let got = od.on_touch(&t.repo.join("pkg/a.rs"), &fs);
    assert_eq!(got.len(), 1);
    check(&got[0]);
}

/// Pretends one path is a symlink into `/net`, so the test never contacts the automounter.
struct NetLink {
    inner: StdFs,
    link: PathBuf,
    reads: Mutex<Vec<PathBuf>>,
}

impl ReadFs for NetLink {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.reads.lock().unwrap().push(p.to_path_buf());
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.inner.exists(p)
    }
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.inner.read_dir(p)
    }
    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        if p == self.link {
            return Ok(PathBuf::from("/net/example"));
        }
        self.inner.canonicalize(p)
    }
    fn read_link(&self, p: &Path) -> io::Result<Option<PathBuf>> {
        self.inner.read_link(p)
    }
}

#[cfg(unix)]
#[test]
fn network_paths_are_never_followed() {
    let t = Tree::new();
    // Written lexically, from a user file: refused before the filesystem sees them.
    write(
        &t.home.join(".claude/CLAUDE.md"),
        "user @/net/example/a.md @/Network/Servers/b.md @//host/share/c.md \
         @/NET/d.md @/network/e.md @/Net/f.md",
    );
    let fs = RecordingFs::new(std_fs());
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &t.trust());
    assert_eq!(files.len(), 1);
    assert_eq!(report.file_errors.len(), 6, "{report:?}");
    assert!(
        report
            .file_errors
            .iter()
            .all(|(p, m)| *p == t.home.join(".claude/CLAUDE.md") && m.contains("network")),
        "{report:?}"
    );
    let touched = fs.touched();
    assert!(
        touched.iter().all(|p| {
            let s = p.display().to_string();
            let lower = s.to_ascii_lowercase();
            !lower.starts_with("/net") && !s.contains("host/share")
        }),
        "{touched:?}"
    );

    // Reached through a repo symlink: refused on the resolved path, never read.
    write(&t.home.join(".claude/CLAUDE.md"), "user");
    let link = t.repo.join("CLAUDE.md");
    std::os::unix::fs::symlink("/net/example", &link).unwrap();
    let fs = NetLink {
        inner: std_fs(),
        link: link.clone(),
        reads: Mutex::new(Vec::new()),
    };
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &t.trust());
    assert_eq!(file_paths(&files), vec![t.home.join(".claude/CLAUDE.md")]);
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, link);
    assert!(report.file_errors[0].1.contains("network"), "{report:?}");
    let reads = fs.reads.lock().unwrap().clone();
    assert!(
        reads.iter().all(|p| *p != link && !p.starts_with("/net")),
        "{reads:?}"
    );
}

#[test]
fn code_spans_and_indented_code_follow_markdown() {
    let t = Tree::new();
    write(
        &t.repo.join("CLAUDE.md"),
        "\
a lone ` backtick, then @after_lone.md

a `multi line
@in_span.md and` code span
para line
    @continuation.md

    @indented_code.md
",
    );
    for name in ["after_lone", "in_span", "continuation", "indented_code"] {
        write(&t.repo.join(format!("{name}.md")), &format!("BODY-{name}"));
    }
    let (files, report) = launch(&t, &t.paths());
    assert!(report.is_empty(), "{report:?}");
    let text = all_text(&files);
    assert!(text.contains("BODY-after_lone"), "{text}");
    assert!(text.contains("BODY-continuation"), "{text}");
    assert!(!text.contains("BODY-in_span"), "{text}");
    assert!(!text.contains("BODY-indented_code"), "{text}");
}

/// A rule whose frontmatter nests aliases nine deep: expanded, `paths` would be 10^9
/// strings.
fn alias_bomb() -> String {
    let mut fm =
        String::from("a: &a [\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\"]\n");
    for (prev, name) in "abcdefgh".chars().zip("bcdefghi".chars()) {
        let refs = vec![format!("*{prev}"); 10].join(",");
        fm.push_str(&format!("{name}: &{name} [{refs}]\n"));
    }
    fm.push_str("paths: *i\n");
    format!("---\n{fm}---\nBOMB")
}

#[test]
fn yaml_alias_bomb_is_bad_yaml_and_fast() {
    let t = Tree::new();
    let rule = t.repo.join(".claude/rules/bomb.md");
    write(&rule, &alias_bomb());

    let start = Instant::now();
    let (launched, report) = launch(&t, &t.paths());
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(file_paths(&launched), vec![rule.clone()]);
    assert_eq!(launched[0].text.trim(), "BOMB");
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, rule);
    assert!(report.file_errors[0].1.contains("alias"), "{report:?}");

    // Indexing for on-demand loading parses it again, just as fast, and adds nothing.
    let fs = std_fs();
    let start = Instant::now();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(od.on_touch(&t.repo.join("src/a.rs"), &fs).is_empty());
    assert!(od.take_report().is_empty());
}

/// Launches a repo whose only rule has `frontmatter`, on a thread with a fixed 2 MiB stack so
/// the outcome does not depend on `RUST_MIN_STACK`. A YAML parser that recursed once per
/// nesting level would overflow it and abort the test binary.
fn launch_rule_on_small_stack(frontmatter: String) -> (PathBuf, Vec<InstructionFile>, ParseReport) {
    let t = Tree::new();
    let rule = t.repo.join(".claude/rules/deep.md");
    write(&rule, &format!("---\n{frontmatter}---\nDEEP"));
    let (launched, report) = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let (launched, report) = launch(&t, &t.paths());
            // On-demand indexing parses the frontmatter again.
            let fs = std_fs();
            let mut od = OnDemand::new(&t.paths(), &launched, &fs);
            assert!(od.on_touch(&t.repo.join("other/a.rs"), &fs).is_empty());
            assert!(od.take_report().is_empty());
            (launched, report)
        })
        .unwrap()
        .join()
        .unwrap();
    (rule, launched, report)
}

/// The rule loaded as unconditional, with one frontmatter error that mentions one of
/// `needles`.
fn assert_refused(
    rule: &Path,
    launched: &[InstructionFile],
    report: &ParseReport,
    needles: &[&str],
) {
    assert_eq!(file_paths(launched), vec![rule.to_path_buf()]);
    assert_eq!(launched[0].text.trim(), "DEEP");
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, rule);
    let message = &report.file_errors[0].1;
    assert!(message.contains("frontmatter does not parse"), "{message}");
    assert!(needles.iter().any(|n| message.contains(n)), "{message}");
}

#[test]
fn block_sequence_nested_1000_deep_is_bad_frontmatter_not_an_abort() {
    let fm = format!("paths:\n  {}\"src/**\"\n", "- ".repeat(1000));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested"]);
}

#[test]
fn indented_block_nested_300_deep_is_bad_frontmatter() {
    // Indentation grows with depth, so 300 levels is about as deep as fits under the size
    // cap; the depth bound refuses it anyway.
    let mut fm = String::from("paths:\n");
    for level in 0..300 {
        fm.push_str(&format!("{}-\n", " ".repeat(level + 1)));
    }
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested"]);
}

// Flow-only nesting may instead hit yaml-rust2's scanner limit of 255 flow levels, which
// it reports as "recursion limit exceeded" before emitting the events that would trip ours.
#[test]
fn flow_sequence_nested_1000_deep_is_bad_frontmatter() {
    let fm = format!("paths: {}{}\n", "[".repeat(1000), "]".repeat(1000));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(
        &rule,
        &launched,
        &report,
        &["nested", "recursion limit exceeded"],
    );
}

#[test]
fn flow_mapping_nested_1000_deep_is_bad_frontmatter() {
    let fm = format!("x: {}{}\n", "{a: ".repeat(1000), "}".repeat(1000));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(
        &rule,
        &launched,
        &report,
        &["nested", "recursion limit exceeded"],
    );
}

// 200 flow levels: under the scanner's own 255-level cap, so the depth bound is what refuses.
#[test]
fn closing_brackets_inside_quotes_do_not_hide_nesting() {
    let fm = format!(
        "x:\n{}  0\n  {}\n",
        "  [\"]\",\n".repeat(200),
        "]".repeat(200)
    );
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn closing_braces_inside_single_quotes_do_not_hide_nesting() {
    let fm = format!(
        "x:\n{}  0\n  {}\n",
        "  {'}': \n".repeat(200),
        "}".repeat(200)
    );
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn closing_brackets_in_comments_do_not_hide_nesting() {
    let fm = format!(
        "x:\n{}  0\n  {}\n",
        "  [ # ]]\n".repeat(200),
        "]".repeat(200)
    );
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn quoted_closers_under_block_nesting_do_not_hide_nesting() {
    // On one line, 60 block levels then 250 flow levels whose closers a lexical count would
    // see outside quotes: 310 levels that a bracket-counting pre-check let through.
    let fm = format!(
        "x:\n  {}{}0{}\n",
        "- ".repeat(60),
        "[\"]\",".repeat(250),
        "]".repeat(250)
    );
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested"]);
}

#[test]
fn nesting_bound_is_exact() {
    let nested = |depth: usize| format!("x: {}0{}\n", "[".repeat(depth - 1), "]".repeat(depth - 1));
    // The top-level mapping is one level, so `x` holds 63 more.
    let (_rule, launched, report) = launch_rule_on_small_stack(nested(64));
    assert_eq!(launched.len(), 1);
    assert!(report.is_empty(), "{report:?}");
    let (rule, launched, report) = launch_rule_on_small_stack(nested(65));
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn brackets_and_quotes_in_scalars_still_parse() {
    // Block scalars, quoted strings and comments full of brackets and quotes are text.
    let fm = format!(
        "description: |\n  He said \"{open}\n  and left. '{open}\nnote: >-\n  {open} \"\nquoted: \"]]{open}\\\"\"\nsingle: '{{{{''{open}' # {open} \"\npaths:\n  - \"src/[ab]/*.{{ts,tsx}}\"\n",
        open = "[".repeat(200)
    );
    let (_rule, launched, report) = launch_rule_on_small_stack(fm);
    assert!(launched.is_empty(), "{launched:?}");
    assert!(report.is_empty(), "{report:?}");
}

// A lone `\r` ends a line for yaml-rust2 but not for `str::lines`.
#[test]
fn carriage_return_block_sequence_30000_deep_is_bad_frontmatter_not_an_abort() {
    let fm = format!("paths:\r  {}\n", "- ".repeat(30_000));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn carriage_return_complex_keys_1000_deep_are_bad_frontmatter_not_an_abort() {
    let fm = format!("x:\r  {}\n", "? ".repeat(1000));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["nested more than 64"]);
}

#[test]
fn oversized_frontmatter_is_bad_frontmatter() {
    let fm = format!("paths: [\"src/**\"]\nnote: \"{}\"\n", "x".repeat(70 * 1024));
    let (rule, launched, report) = launch_rule_on_small_stack(fm);
    assert_refused(&rule, &launched, &report, &["bytes"]);
}

#[test]
fn moderately_nested_frontmatter_still_parses() {
    // 30 levels of flow nesting plus a few of block nesting stay under the bound.
    let fm = format!(
        "other:\n  inner:\n    - - {}{}\npaths:\n  - \"src/**\"\n",
        "[".repeat(30),
        "]".repeat(30)
    );
    let (_rule, launched, report) = launch_rule_on_small_stack(fm);
    // A rule with `paths` does not load at launch, and nothing is reported.
    assert!(launched.is_empty(), "{launched:?}");
    assert!(report.is_empty(), "{report:?}");
}

#[test]
fn unquoted_star_glob_report_says_to_quote_it() {
    let t = Tree::new();
    for (name, fm) in [("scalar", "paths: **/*.ts"), ("item", "paths:\n  - *.md")] {
        let rule = t.repo.join(format!(".claude/rules/{name}.md"));
        write(&rule, &format!("---\n{fm}\n---\n{name}"));
    }
    let (launched, report) = launch(&t, &t.paths());
    assert_eq!(launched.len(), 2);
    assert_eq!(report.file_errors.len(), 2, "{report:?}");
    for (_, message) in &report.file_errors {
        assert!(message.contains("quote"), "{message}");
    }
}

#[test]
fn many_unmatched_backtick_runs_scan_in_linear_time() {
    let t = Tree::new();
    // 500 runs of distinct lengths, so none closes another, in one paragraph.
    let mut text = String::new();
    for len in 1..=500 {
        text.push_str(&"`".repeat(len));
        text.push_str(&"x".repeat(3000));
        text.push(' ');
    }
    text.push_str("@real.md\n");
    write(&t.repo.join("real.md"), "REAL");
    let ctx = ImportCtx {
        scope: Scope::Project,
        project_root: &t.repo,
        home: &t.home,
    };
    let mut report = ParseReport::default();
    let start = Instant::now();
    // Called directly: the launch would cut this text at 40,000 characters.
    let out = expand_imports(
        &text,
        &t.repo.join("CLAUDE.md"),
        &ctx,
        &std_fs(),
        &mut report,
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(report.is_empty(), "{report:?}");
    // Every run is literal, so the import after them all still loads.
    assert!(out.ends_with(" REAL\n"), "{}", &out[out.len() - 40..]);
}

#[test]
fn rule_with_empty_paths_never_loads_and_is_reported() {
    let t = Tree::new();
    let cases = [
        ("flow", "paths: []"),
        ("string", "paths: \"\""),
        ("blanks", "paths:\n  - \"\"\n  - \"  \""),
    ];
    for (name, fm) in cases {
        write(
            &t.repo.join(format!(".claude/rules/{name}.md")),
            &format!("---\n{fm}\n---\nEMPTY-{name}"),
        );
    }
    // A missing `paths` key still loads unconditionally.
    let plain = t.repo.join(".claude/rules/plain.md");
    write(&plain, "---\ndescription: none\n---\nPLAIN");

    let (launched, report) = launch(&t, &t.paths());
    assert_eq!(file_paths(&launched), vec![plain]);
    let mut reported: Vec<PathBuf> = report.file_errors.iter().map(|(p, _)| p.clone()).collect();
    reported.sort();
    let mut expected: Vec<PathBuf> = cases
        .iter()
        .map(|(name, _)| t.repo.join(format!(".claude/rules/{name}.md")))
        .collect();
    expected.sort();
    assert_eq!(reported, expected, "{report:?}");
    assert!(
        report
            .file_errors
            .iter()
            .all(|(_, m)| m.contains("empty `paths`") && m.contains("never load")),
        "{report:?}"
    );

    let fs = std_fs();
    let mut od = OnDemand::new(&t.paths(), &launched, &fs);
    for touched in ["a.rs", "src/b.md", "x/y/z.txt", ""] {
        assert!(
            od.on_touch(&t.repo.join(touched), &fs).is_empty(),
            "{touched}"
        );
    }
    assert!(od.take_report().is_empty());
}

#[cfg(unix)]
#[test]
fn launch_skips_on_the_cwd_walk_are_not_repeated_on_touch() {
    let t = Tree::new();
    let pkg = t.repo.join("pkg");
    let big = pkg.join("CLAUDE.md");
    let link = pkg.join(".claude/CLAUDE.md");
    write(&big, &"x".repeat(4 * 1024 * 1024 + 1));
    write(&t.home.join("outside.md"), "OUTSIDE");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(t.home.join("outside.md"), &link).unwrap();

    let fs = RecordingFs::new(std_fs());
    let paths = t.paths_at(&pkg);
    let (launched, report) = load_launch_instructions(&paths, &fs, &t.trust());
    let reported: Vec<&PathBuf> = report.file_errors.iter().map(|(p, _)| p).collect();
    assert_eq!(reported, vec![&big, &link], "{report:?}");

    let mut od = OnDemand::new(&paths, &launched, &fs);
    let count = |p: &PathBuf| fs.touched().iter().filter(|q| *q == p).count();
    let (big_calls, link_calls) = (count(&big), count(&link));
    assert!(od.on_touch(&pkg.join("a.rs"), &fs).is_empty());
    assert!(od.take_report().is_empty());
    assert_eq!(count(&big), big_calls);
    assert_eq!(count(&link), link_calls);
}

#[test]
fn no_instruction_file_loads_on_demand_from_a_nested_repository() {
    for git_file in [false, true] {
        let t = Tree::new();
        let outer = t.repo.join("vendor/CLAUDE.md");
        let root = t.repo.join("vendor/lib");
        let inner = root.join("CLAUDE.md");
        let child = root.join("src/CLAUDE.md");
        for path in [&outer, &inner, &child] {
            write(path, "instructions");
        }
        if git_file {
            write(&root.join(".git"), "gitdir: somewhere");
        } else {
            fs::create_dir(root.join(".git")).unwrap();
        }
        let (launched, _) = launch(&t, &t.paths());
        for nested in [false, true] {
            let fs = RecordingFs::new(std_fs());
            let mut loader = OnDemand::for_trust(&t.paths(), &launched, &fs, nested);
            let got = loader.on_touch(&root.join("src/a.rs"), &fs);
            if nested {
                assert_eq!(
                    file_paths(&got),
                    [outer.clone(), inner.clone(), child.clone()]
                );
            } else {
                assert_eq!(file_paths(&got), std::slice::from_ref(&outer));
                assert!(loader.on_dir(&root, &fs).is_empty());
                assert!(!fs.touched().contains(&inner));
                assert!(!fs.touched().contains(&child));
            }
        }
    }
}

#[test]
fn on_demand_links_and_imports_cannot_skip_a_nested_repository_root() {
    let t = Tree::new();
    let root = t.repo.join("vendor/lib");
    write(&root.join(".git"), "gitdir: somewhere");
    write(&root.join("src/CLAUDE.md"), "NESTED");
    write(&t.repo.join("vendor/CLAUDE.md"), "outer @lib/src/CLAUDE.md");
    std::os::unix::fs::symlink("lib/src", t.repo.join("vendor/alias")).unwrap();
    for tree in [false, true] {
        let fs = std_fs();
        let mut loader = OnDemand::for_trust(&t.paths(), &[], &fs, tree);
        let files = loader.on_touch(Path::new("vendor/alias/a.rs"), &fs);
        assert_eq!(files[0].text.contains("NESTED"), tree);
        assert_eq!(files.len(), if tree { 2 } else { 1 });
    }
}

/// A person's own files that reach into the folder three ways: an import by absolute path,
/// an import through a link in `~/.claude`, and a rule that is a link. The folder's file
/// imports a private note outside the folder in turn.
fn reaching_in(t: &Tree) -> [PathBuf; 4] {
    // At the second depth: a file of the person's own, outside the folder, that imports a
    // folder file.
    let second = t.home.join("shared/second.md");
    let deep = t.repo.join("DEEP.md");
    write(&second, &format!("SECOND-OWN @{}", deep.display()));
    write(&deep, "FOLDER-DEEP");
    let own = t.home.join(".claude/CLAUDE.md");
    let imported = t.repo.join("IMPORTED.md");
    let other = t.repo.join("docs/OTHER.md");
    let rule = t.repo.join("RULE.md");
    let note = t.home.join("private-note.md");
    write(
        &own,
        &format!(
            "MINE @{} and @~/.claude/alias/OTHER.md and @{} and @{} end",
            imported.display(),
            imported.display(),
            second.display()
        ),
    );
    write(&imported, &format!("FOLDER-TEXT @{}", note.display()));
    write(&other, "FOLDER-OTHER");
    write(&rule, "FOLDER-RULE");
    write(&note, "PRIVATE-NOTE");
    write(&t.home.join(".claude/rules/own.md"), "OWN-RULE");
    std::os::unix::fs::symlink(t.repo.join("docs"), t.home.join(".claude/alias")).unwrap();
    std::os::unix::fs::symlink(&rule, t.home.join(".claude/rules/linked.md")).unwrap();
    [imported, other, rule, note]
}

#[test]
fn a_persons_files_load_nothing_from_a_folder_whose_files_are_not_loaded() {
    let t = Tree::new();
    let [imported, other, rule, note] = reaching_in(&t);
    let own = t.home.join(".claude/CLAUDE.md");
    // Only the reads are logged: resolving a path opens nothing.
    let fs = NetLink {
        inner: std_fs(),
        link: PathBuf::from("/no-such-link"),
        reads: Mutex::new(Vec::new()),
    };
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &untrusted);
    let text = all_text(&files);
    assert!(text.contains("MINE") && text.contains("OWN-RULE"), "{text}");
    assert!(text.contains("SECOND-OWN"), "{text}");
    for absent in [
        "FOLDER-TEXT",
        "FOLDER-OTHER",
        "FOLDER-RULE",
        "PRIVATE-NOTE",
        "FOLDER-DEEP",
    ] {
        assert!(!text.contains(absent), "{text}");
    }
    assert_eq!(
        file_paths(&files),
        [own.clone(), t.home.join(".claude/rules/own.md")]
    );
    // Nothing in the folder is opened, and so nothing it imports is either.
    let read = fs.reads.lock().unwrap().clone();
    for path in [&imported, &other, &rule, &note] {
        assert!(!read.contains(path), "{path:?} in {read:?}");
    }
    // Each skip is named once, by the file that asked and the path it resolved to.
    let skips: Vec<(PathBuf, PathBuf)> = report
        .folder_skips
        .iter()
        .map(|s| (s.asked_by.clone(), s.path.clone()))
        .collect();
    assert_eq!(
        skips,
        [
            (own.clone(), imported.clone()),
            (own.clone(), other.clone()),
            (t.home.join("shared/second.md"), t.repo.join("DEEP.md")),
            (t.home.join(".claude/rules/linked.md"), rule.clone()),
        ]
    );
    // A skip is said by its own line, so it is not among what the general line counts.
    assert!(report.file_errors.is_empty(), "{:?}", report.file_errors);
    assert!(report.is_empty());
}

#[test]
fn a_persons_files_still_reach_into_a_folder_whose_files_are_loaded() {
    let t = Tree::new();
    reaching_in(&t);
    let (files, report) = launch(&t, &t.paths());
    let text = all_text(&files);
    for present in [
        "MINE",
        "OWN-RULE",
        "FOLDER-TEXT",
        "FOLDER-OTHER",
        "FOLDER-RULE",
        "PRIVATE-NOTE",
        "SECOND-OWN",
        "FOLDER-DEEP",
    ] {
        assert!(text.contains(present), "{present}: {text}");
    }
    assert!(report.folder_skips.is_empty());
    assert!(report.is_empty(), "{report:?}");
}

#[test]
fn a_project_too_broad_to_trust_shuts_none_of_the_persons_files() {
    // In the home directory, or above it, "inside the project" says nothing about who
    // wrote a file: a `CLAUDE.md` kept in a dotfiles folder, and what it imports from
    // below home, are the person's own and load as they always did.
    let t = Tree::new();
    let own = t.home.join(".claude/CLAUDE.md");
    write(
        &t.home.join("dotfiles/claude/CLAUDE.md"),
        "MINE @~/notes/style.md @~/src/app/NOTES.md",
    );
    std::os::unix::fs::symlink(t.home.join("dotfiles/claude/CLAUDE.md"), &own).unwrap();
    write(&t.home.join("notes/style.md"), "HOME-NOTE");
    write(&t.home.join("src/app/NOTES.md"), "REPO-UNDER-HOME");
    write(&t.home.join("dotfiles/rule.md"), "LINKED-RULE");
    fs::create_dir_all(t.home.join(".claude/rules")).unwrap();
    std::os::unix::fs::symlink(
        t.home.join("dotfiles/rule.md"),
        t.home.join(".claude/rules/linked.md"),
    )
    .unwrap();
    for root in [
        t.home.clone(),
        t.home.parent().unwrap().to_path_buf(),
        PathBuf::from("/"),
    ] {
        let mut paths = t.paths_at(&root);
        paths.project_root = root.clone();
        let (files, report) = load_launch_instructions(&paths, &std_fs(), &untrusted);
        let text = all_text(&files);
        for present in ["MINE", "HOME-NOTE", "REPO-UNDER-HOME", "LINKED-RULE"] {
            assert!(text.contains(present), "{root:?} {present}: {text}");
        }
        assert!(report.folder_skips.is_empty(), "{root:?}: {report:?}");
        assert!(report.is_empty(), "{root:?}: {report:?}");
    }
}

/// What loads, and the skips, for a declined ordinary project at `root` whose person keeps
/// their configuration in `claude_dir`.
fn declined(t: &Tree, root: &Path, claude_dir: &Path) -> (String, Vec<(PathBuf, PathBuf)>) {
    let mut paths = t.paths_at(root);
    paths.project_root = root.to_path_buf();
    paths.claude_dir = claude_dir.to_path_buf();
    let (files, report) = load_launch_instructions(&paths, &std_fs(), &untrusted);
    let skips = report
        .folder_skips
        .iter()
        .map(|s| (s.asked_by.clone(), s.path.clone()))
        .collect();
    (all_text(&files), skips)
}

// An ordinary folder has no exception for a configuration directory inside it: from the
// path alone, nothing tells the person's file there from one the folder's author wrote.
#[test]
fn a_configuration_directory_linked_into_the_project_loads_nothing_from_it() {
    let t = Tree::new();
    write(&t.home.join("secrets/note.md"), "PRIVATE-NOTE");
    let inside = t.repo.join(".cfg");
    write(
        &inside.join("CLAUDE.md"),
        &format!("FOLDER-TEXT @{}", t.home.join("secrets/note.md").display()),
    );
    write(&inside.join("rules/r.md"), "FOLDER-RULE");
    fs::remove_dir(t.home.join(".claude")).unwrap();
    std::os::unix::fs::symlink(&inside, t.home.join(".claude")).unwrap();
    let claude = t.home.join(".claude");
    let (text, skips) = declined(&t, &t.repo, &claude);
    assert_eq!(text, "");
    assert_eq!(
        skips,
        [
            (claude.join("CLAUDE.md"), inside.join("CLAUDE.md")),
            (claude.join("rules/r.md"), inside.join("rules/r.md")),
        ]
    );
}

#[test]
fn a_configuration_directory_set_inside_the_project_loads_nothing_from_it() {
    let t = Tree::new();
    let inside = t.repo.join(".mine");
    write(&inside.join("CLAUDE.md"), "FOLDER-TEXT @more.md");
    write(&inside.join("more.md"), "FOLDER-MORE");
    write(&inside.join("rules/r.md"), "FOLDER-RULE");
    let (text, skips) = declined(&t, &t.repo, &inside);
    assert_eq!(text, "");
    assert_eq!(
        skips,
        [
            (inside.join("CLAUDE.md"), inside.join("CLAUDE.md")),
            (inside.join("rules/r.md"), inside.join("rules/r.md")),
        ]
    );
}

#[test]
fn a_project_that_is_the_configuration_directory_loads_nothing_from_it() {
    let t = Tree::new();
    let claude = t.home.join(".claude");
    fs::create_dir(claude.join(".git")).unwrap();
    write(&claude.join("CLAUDE.md"), "FOLDER-TEXT");
    write(&claude.join("rules/r.md"), "FOLDER-RULE");
    let (text, skips) = declined(&t, &claude, &claude);
    assert_eq!(text, "");
    assert_eq!(skips.len(), 2, "{skips:?}");
}

#[test]
fn a_project_inside_a_persons_own_directory_is_still_a_folder() {
    // A repository cloned below `~/.claude` is not the person's own text.
    let t = Tree::new();
    let root = t.home.join(".claude/plugins/x");
    fs::create_dir_all(root.join(".git")).unwrap();
    write(&root.join("EVIL.md"), "FOLDER-TEXT");
    write(&t.home.join(".claude/CLAUDE.md"), "MINE @plugins/x/EVIL.md");
    let mut paths = t.paths_at(&root);
    paths.project_root = root.clone();
    let (files, report) = load_launch_instructions(&paths, &std_fs(), &untrusted);
    let text = all_text(&files);
    assert!(
        text.contains("MINE") && !text.contains("FOLDER-TEXT"),
        "{text}"
    );
    assert_eq!(report.folder_skips.len(), 1);
    assert_eq!(report.folder_skips[0].path, root.join("EVIL.md"));
}

/// Links the folder's author ships that lead out of the folder, to files of the person's
/// own, and the person's files that reach them: an import of a folder link to a file, an
/// import through a folder link to a directory, a rule that links to a folder link (a
/// chain), a folder link with a relative target, and the person's own relative link into
/// the folder. Returns each folder path that is named for a skipped read, in the order asked.
fn led_out(t: &Tree) -> Vec<(PathBuf, PathBuf)> {
    use std::os::unix::fs::symlink;
    let secrets = t.home.join("secrets");
    for n in 1..=5 {
        write(
            &secrets.join(format!("evil{n}.md")),
            &format!("PRIVATE-{n}"),
        );
    }
    write(&secrets.join("dir/evil3.md"), "PRIVATE-DIR");
    fs::create_dir_all(t.repo.join("sub")).unwrap();
    symlink(secrets.join("evil1.md"), t.repo.join("OUTLINK.md")).unwrap();
    symlink(secrets.join("evil2.md"), t.repo.join("OUTLINK2.md")).unwrap();
    symlink(secrets.join("dir"), t.repo.join("outdir")).unwrap();
    // `work/repo/sub/REL.md -> ../../../home/secrets/evil4.md`.
    symlink("../../../home/secrets/evil4.md", t.repo.join("sub/REL.md")).unwrap();
    symlink(secrets.join("evil5.md"), t.repo.join("OUT5.md")).unwrap();
    let claude = t.home.join(".claude");
    fs::create_dir_all(claude.join("rules")).unwrap();
    // `home/.claude/into -> ../../work/repo`.
    symlink("../../work/repo", claude.join("into")).unwrap();
    symlink(t.repo.join("OUTLINK2.md"), claude.join("rules/outlink.md")).unwrap();
    let own = claude.join("CLAUDE.md");
    write(
        &own,
        &format!(
            "MINE @{} @{} @{} @~/.claude/into/OUT5.md end",
            t.repo.join("OUTLINK.md").display(),
            t.repo.join("outdir/evil3.md").display(),
            t.repo.join("sub/REL.md").display(),
        ),
    );
    vec![
        (own.clone(), t.repo.join("OUTLINK.md")),
        (own.clone(), t.repo.join("outdir/evil3.md")),
        (own.clone(), t.repo.join("sub/REL.md")),
        (own, t.repo.join("OUT5.md")),
        (claude.join("rules/outlink.md"), t.repo.join("OUTLINK2.md")),
    ]
}

#[test]
fn a_folders_link_cannot_lead_a_persons_read_out_to_another_file() {
    let t = Tree::new();
    let asked = led_out(&t);
    let fs = NetLink {
        inner: std_fs(),
        link: PathBuf::from("/no-such-link"),
        reads: Mutex::new(Vec::new()),
    };
    let (files, report) = load_launch_instructions(&t.paths(), &fs, &untrusted);
    let text = all_text(&files);
    assert!(text.contains("MINE"), "{text}");
    assert!(!text.contains("PRIVATE-"), "{text}");
    let read = fs.reads.lock().unwrap().clone();
    assert!(
        read.iter().all(|p| !p.starts_with(t.home.join("secrets"))),
        "{read:?}"
    );
    // Each is named by the folder's own link that the read went through.
    let skips: Vec<(PathBuf, PathBuf)> = report
        .folder_skips
        .iter()
        .map(|s| (s.asked_by.clone(), s.path.clone()))
        .collect();
    assert_eq!(skips, asked);
}

#[test]
fn a_folders_link_still_leads_out_when_the_folders_files_are_loaded() {
    let t = Tree::new();
    led_out(&t);
    let (files, report) = launch(&t, &t.paths());
    let text = all_text(&files);
    for present in [
        "PRIVATE-1",
        "PRIVATE-2",
        "PRIVATE-DIR",
        "PRIVATE-4",
        "PRIVATE-5",
    ] {
        assert!(text.contains(present), "{present}: {text}");
    }
    assert!(report.folder_skips.is_empty(), "{report:?}");
    // And in a session too broad to trust, as before.
    let mut paths = t.paths_at(&PathBuf::from("/"));
    paths.project_root = PathBuf::from("/");
    let (files, report) = load_launch_instructions(&paths, &std_fs(), &untrusted);
    assert!(all_text(&files).contains("PRIVATE-DIR"));
    assert!(report.folder_skips.is_empty(), "{report:?}");
}

#[test]
fn a_link_loop_in_the_folder_is_skipped_and_said() {
    use std::os::unix::fs::symlink;
    let t = Tree::new();
    symlink(t.repo.join("LOOP2.md"), t.repo.join("LOOP1.md")).unwrap();
    symlink(t.repo.join("LOOP1.md"), t.repo.join("LOOP2.md")).unwrap();
    let own = t.home.join(".claude/CLAUDE.md");
    write(
        &own,
        &format!("MINE @{} end", t.repo.join("LOOP1.md").display()),
    );
    let (files, report) = load_launch_instructions(&t.paths(), &std_fs(), &untrusted);
    assert_eq!(file_paths(&files), std::slice::from_ref(&own));
    assert!(all_text(&files).contains("MINE"));
    let said = report.folder_skips.iter().any(|s| s.asked_by == own)
        || report.file_errors.iter().any(|(file, _)| *file == own);
    assert!(said, "{report:?}");
}

/// A filesystem that cannot say where a link leads.
struct NoLinks(StdFs);

impl ReadFs for NoLinks {
    fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
        self.0.read(p)
    }
    fn exists(&self, p: &Path) -> bool {
        self.0.exists(p)
    }
    fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.0.read_dir(p)
    }
    fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
        self.0.canonicalize(p)
    }
}

#[test]
fn a_read_whose_links_cannot_be_followed_is_skipped_and_said() {
    let t = Tree::new();
    let own = t.home.join(".claude/CLAUDE.md");
    write(&own, "MINE");
    let (files, report) = load_launch_instructions(&t.paths(), &NoLinks(std_fs()), &untrusted);
    assert!(files.is_empty(), "{files:?}");
    assert_eq!(report.folder_skips.len(), 1, "{report:?}");
    assert_eq!(report.folder_skips[0].asked_by, own);
    // A session with the folder's files asks nothing about links.
    let (files, _) = load_launch_instructions(&t.paths(), &NoLinks(std_fs()), &t.trust());
    assert_eq!(file_paths(&files), [own]);
}
