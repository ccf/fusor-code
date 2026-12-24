//! Subagent files as sidekick roles: headers, limits, precedence and trust.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_config::roles::{Role, RoleCatalog};
use fusor_config::{ConfigPaths, MAX_INSTRUCTION_BYTES, Scope, StdFs, TrustState, load_settings};
use fusor_protocol::Effort;
use tempfile::TempDir;

struct Tree {
    _dir: TempDir,
    base: PathBuf,
    paths: ConfigPaths,
    fs: StdFs,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("repo");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(base.join("home")).unwrap();
        let var = |name: &str, dir: &str| (name.to_owned(), base.join(dir).display().to_string());
        let env = BTreeMap::from([
            var("HOME", "home"),
            var("CLAUDE_CONFIG_DIR", "cc"),
            var("FUSOR_HOME", "user"),
        ]);
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, &root, &fs);
        paths.managed_dir = Some(base.join("managed"));
        Self {
            _dir: dir,
            base,
            paths,
            fs,
        }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.base.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// A role file with these extra header lines.
    fn role(&self, file: &str, name: &str, extra: &str) -> PathBuf {
        let text = format!("---\nname: {name}\ndescription: Does {name}.\n{extra}\n---\nBody.\n");
        self.write(file, &text)
    }

    fn catalog(&self, trust: TrustState) -> RoleCatalog {
        self.reading(trust, |_| true)
    }

    fn reading(
        &self,
        trust: TrustState,
        can_read: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> RoleCatalog {
        let (settings, _) = load_settings(&self.paths, &self.fs, trust, None);
        RoleCatalog::new(&self.paths, &self.fs, trust, &settings, Arc::new(can_read))
    }

    fn launch(&self) -> RoleCatalog {
        self.catalog(TrustState::Trusted)
    }

    /// The role one personal file with these header lines gives, or why it gives none.
    fn read(&self, extra: &str) -> Result<Role, String> {
        let file = self.role("cc/agents/one.md", "one", extra);
        let c = self.launch();
        c.get("one").cloned().ok_or_else(|| why(&c, &file))
    }
}

fn names(c: &RoleCatalog) -> Vec<&str> {
    c.all().map(|r| r.name.as_str()).collect()
}

fn why(c: &RoleCatalog, file: &Path) -> String {
    let found = c.diagnostics().iter().filter(|(p, _)| p == file);
    found
        .map(|(_, why)| why.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn roles_are_named_by_their_header_in_any_subfolder() {
    let t = Tree::new();
    let file = t.role("repo/.claude/agents/docs/a.md", "check-links", "");
    t.role("cc/agents/x/y/z.md", "Code Reviewer", "");
    let readme = t.write("cc/agents/README.md", "# About these agents\n");
    let nameless = t.write("cc/agents/n.md", "---\ndescription: D.\n---\n");
    t.write(
        "cc/agents/notes.txt",
        "---\nname: no\ndescription: D.\n---\n",
    );
    let c = t.launch();
    assert_eq!(names(&c), ["Code Reviewer", "check-links"]);
    let role = c.get("check-links").unwrap();
    assert_eq!(role.source, file);
    assert_eq!(role.scope, Scope::Project);
    assert_eq!(role.description, "Does check-links.");
    // Files kept beside the roles are no fault, so they are apart from the warnings.
    assert!(c.diagnostics().is_empty(), "{:?}", c.diagnostics());
    assert_eq!(c.documentation(), [readme, nameless]);
}

#[test]
fn a_name_that_cannot_be_used_or_a_missing_description_is_reported() {
    let t = Tree::new();
    let long = "x".repeat(257);
    for name in ["plugin:role", "'-x'", long.as_str(), "\"a\\u0007b\""] {
        let file = t.role("cc/agents/one.md", name, "");
        let c = t.launch();
        assert!(names(&c).is_empty(), "{name}");
        assert_eq!(why(&c, &file), "invalid role name");
    }
    let file = t.write("cc/agents/one.md", "---\nname: one\n---\nBody.");
    assert_eq!(why(&t.launch(), &file), "missing description");
}

#[test]
fn a_header_gives_every_field_of_a_role() {
    let t = Tree::new();
    let role = t
        .read(
            "tools: Read, Grep, Edit, WebFetch, Agent(helper)\ndisallowedTools: [Edit]\n\
             permissionMode: manual\nmodel: haiku\neffort: high\nmaxTurns: 12\n\
             skills: [release, 'review:links']\nisolation: worktree",
        )
        .unwrap();
    assert_eq!(role.limits.tools.unwrap(), ["Read", "Grep"]);
    assert_eq!(role.limits.disallowed, ["Edit"]);
    assert_eq!(role.ignored_tools, ["WebFetch", "Agent(helper)"]);
    assert_eq!(role.mode, Some("default"));
    assert_eq!(role.model.as_deref(), Some("haiku"));
    assert_eq!(role.effort, Some(Effort::High));
    assert_eq!(role.max_turns, Some(12));
    assert_eq!(role.skills, ["release", "review:links"]);
    assert!(role.worktree);

    let plain = t.read("model: inherit").unwrap();
    assert_eq!(plain.limits.tools, None);
    assert!(plain.limits.disallowed.is_empty());
    assert_eq!((plain.mode, plain.model, plain.effort), (None, None, None));
    assert_eq!(plain.max_turns, None);
    assert!(plain.skills.is_empty() && !plain.worktree);
}

#[test]
fn unsupported_fields_are_reported_and_give_nothing() {
    let t = Tree::new();
    let file = t.role(
        "cc/agents/one.md",
        "one",
        "color: red\nmemory: user\nmcpServers: [tracker]\nbackground: true\nnews: 1",
    );
    let c = t.launch();
    assert_eq!(names(&c), ["one"]);
    assert_eq!(
        why(&c, &file),
        "ignored mcpServers, memory, background, color"
    );
}

#[test]
fn a_projects_role_comes_before_a_personal_one() {
    let t = Tree::new();
    // Each file is lower in the order than the one before it.
    let files = [
        "managed/.fusor/agents/a.md",
        "managed/.claude/agents/a.md",
        "repo/.fusor/agents/b.md",
        "repo/.claude/agents/b.md",
        "user/agents/c.md",
        "cc/agents/c.md",
    ]
    .map(|file| t.role(file, "same", ""));
    for (i, file) in files.iter().enumerate() {
        let c = t.launch();
        assert_eq!(c.get("same").unwrap().source, *file);
        for lower in &files[i + 1..] {
            let shadowed = format!("shadowed by {}", file.display());
            assert_eq!(why(&c, lower), shadowed);
        }
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn only_the_agents_folders_in_the_projects_root_are_read() {
    let t = Tree::new();
    t.role("repo/src/.claude/agents/a.md", "nested", "");
    t.role("repo/.claude/agents/b.md", "root", "");
    let mut paths = t.paths.clone();
    paths.cwd = t.base.join("repo/src");
    let (settings, _) = load_settings(&paths, &t.fs, TrustState::Trusted, None);
    let read = Arc::new(|_: &Path| true);
    let c = RoleCatalog::new(&paths, &t.fs, TrustState::Trusted, &settings, read);
    assert_eq!(names(&c), ["root"]);
}

#[test]
fn two_files_with_one_name_are_a_tie() {
    let t = Tree::new();
    t.role("repo/.claude/agents/a.md", "same", "");
    let second = t.role("repo/.claude/agents/deep/b.md", "same", "");
    t.role("cc/agents/a.md", "same", "");
    t.role("cc/agents/b.md", "other", "");
    let c = t.launch();
    assert_eq!(names(&c), ["other"]);
    assert!(why(&c, &second).starts_with("ambiguous role definition with"));
}

#[test]
fn a_broken_or_disabled_winner_exposes_no_other() {
    let t = Tree::new();
    for (file, broken) in [
        // The name can still be read.
        ("a.md", "---\nname: role\n---\nNo description."),
        // Only its line can.
        ("a.md", "---\nname: 'role' # mine\nbad: [\n---\nBody."),
        ("a.md", "---\nname: role\nno closing delimiter"),
        // The file's name is all there is.
        ("role.md", "---\n- a list\n---\nBody."),
    ] {
        let winner = t.write(&format!("repo/.claude/agents/{file}"), broken);
        t.role("cc/agents/mine.md", "role", "");
        let c = t.launch();
        assert!(names(&c).is_empty(), "{broken}");
        assert_ne!(why(&c, &winner), "");
        fs::remove_file(winner).unwrap();
    }
    assert_eq!(names(&t.launch()), ["role"]);

    // The policy's refusal hides the header, and a dangling link has none.
    let refused = t.role("repo/.claude/agents/role.md", "role", "");
    let hidden = refused.clone();
    let c = t.reading(TrustState::Trusted, move |p| p != hidden);
    assert!(names(&c).is_empty());
    assert_eq!(why(&c, &refused), "role file read refused");
    fs::remove_file(&refused).unwrap();
    symlink("missing.md", &refused).unwrap();
    assert!(names(&t.launch()).is_empty());
    fs::remove_file(&refused).unwrap();

    let project = t.role("repo/.claude/agents/a.md", "role", "");
    t.role("cc/agents/b.md", "docs", "");
    let off = r#"{"agents":{"role":{"enabled":false}},"skills":{"docs":{"enabled":false}}}"#;
    t.write("user/settings.json", off);
    let c = t.launch();
    assert_eq!(names(&c), ["docs"], "a skill of the same name is apart");
    assert_eq!(why(&c, &project), "turned off in settings");
}

#[test]
fn a_limit_that_cannot_be_kept_withholds_the_role() {
    let t = Tree::new();
    for extra in [
        "tools: Bash(git *)",
        "tools: Read, Bash (git *)",
        "tools: [Read, 'Bash(git *']",
        "tools: WebFetch, Agent(x)",
        "tools:",
        "tools: []",
        "tools: {Read: true}",
        "tools: Read\ndisallowedTools: Read",
        "disallowedTools: {Bash: true}",
        "disallowedTools: [Bash, 3]",
        "disallowedTools: Bash(git *, Write",
        "disallowedTools: '*'",
        "hooks: {PreToolUse: []}",
        "permissionMode: careful",
        "permissionMode: 1",
        "permissionMode:",
        "maxTurns: 0",
        "maxTurns: -1",
        "maxTurns: many",
        "isolation: container",
        "effort: huge",
        "model: [a]",
        "description: again",
    ] {
        let refused = t.read(extra).err().expect(extra);
        assert_ne!(refused, "", "{extra}");
        // Values can be private, so the reason names the field alone.
        assert!(!refused.contains("git") && !refused.contains("careful"));
    }
}

#[test]
fn a_denied_pattern_removes_the_whole_tool() {
    let t = Tree::new();
    let role = t
        .read("tools: Bash, Read\ndisallowedTools: Bash(git push *), mcp__x__*, Report")
        .unwrap();
    assert_eq!(role.limits.tools.unwrap(), ["Read"]);
    assert_eq!(role.limits.disallowed, ["Bash"]);
    assert_eq!(role.ignored_tools, ["mcp__x__*", "Report"]);
}

#[test]
fn a_patch_tool_is_listed_as_the_calls_it_makes_and_excluded_by_name() {
    let t = Tree::new();
    let role = t.read("tools: Read, apply_patch, MultiEdit").unwrap();
    assert_eq!(role.limits.tools.unwrap(), ["Read", "Write", "Edit"]);
    let role = t
        .read("tools: Write, Edit\ndisallowedTools: apply_patch")
        .unwrap();
    assert_eq!(role.limits.tools.unwrap(), ["Write", "Edit"]);
    assert_eq!(role.limits.disallowed, ["apply_patch"]);
}

#[test]
fn an_untrusted_folder_supplies_no_role_even_through_a_personal_link() {
    let t = Tree::new();
    t.role("repo/.claude/agents/a.md", "project", "");
    t.role("user/agents/b.md", "personal", "");
    symlink(t.base.join("repo/.claude"), t.base.join("cc")).unwrap();
    assert_eq!(names(&t.catalog(TrustState::Untrusted)), ["personal"]);
    let c = t.launch();
    assert_eq!(names(&c), ["personal", "project"]);
    assert_eq!(c.get("project").unwrap().scope, Scope::Project);
    // A single linked file cannot leave its folder either.
    let link = t.base.join("user/agents/link.md");
    symlink(t.base.join("repo/.claude/agents/a.md"), &link).unwrap();
    let c = t.catalog(TrustState::Untrusted);
    assert_eq!(names(&c), ["personal"]);
    assert!(why(&c, &link).contains("outside the agents directory"));
}

#[test]
fn a_repository_cannot_switch_a_role() {
    let t = Tree::new();
    t.role("cc/agents/a.md", "one", "");
    t.role("cc/agents/b.md", "two", "");
    t.write(
        "user/settings.json",
        r#"{"agents":{"two":{"enabled":false}}}"#,
    );
    for file in [
        "repo/.fusor/settings.json",
        "repo/.fusor/settings.local.json",
        "repo/.claude/settings.json",
    ] {
        t.write(
            file,
            r#"{"agents":{"one":{"enabled":false},"two":{"enabled":true}},"strictPluginOnlyCustomization":true}"#,
        );
    }
    assert_eq!(names(&t.launch()), ["one"]);
    let (settings, report) = load_settings(&t.paths, &t.fs, TrustState::Trusted, None);
    assert!(settings.role_enabled("one") && !settings.role_enabled("two"));
    let refused = report.refused_repo_keys.iter();
    let files: BTreeSet<_> = refused
        .filter(|k| k.pointer.starts_with("/agents"))
        .map(|k| &k.file)
        .collect();
    assert_eq!(files.len(), 3);
}

#[test]
fn a_managed_limit_to_plugins_turns_roles_off() {
    let t = Tree::new();
    t.role("managed/.claude/agents/a.md", "central", "");
    t.role("repo/.claude/agents/a.md", "project", "");
    let own = t.role("cc/agents/a.md", "own", "");
    for (value, limited) in [
        ("true", true),
        (r#"["hooks","agents"]"#, true),
        // As in Claude Code, a value of another type locks everything.
        (r#"{"agents":false}"#, true),
        (r#""agents""#, true),
        (r#"["skills","agent"]"#, false),
        ("false", false),
    ] {
        let text = format!(r#"{{"strictPluginOnlyCustomization":{value}}}"#);
        t.write("managed/managed-settings.json", &text);
        let mut c = t.launch();
        c.refresh(&t.fs);
        if limited {
            assert_eq!(names(&c), ["central"], "{value}");
            let folder = own.parent().unwrap();
            assert!(why(&c, folder).contains("strictPluginOnlyCustomization"));
        } else {
            assert_eq!(names(&c), ["central", "own", "project"], "{value}");
        }
    }
}

#[test]
fn a_new_role_waits_for_a_refresh_and_a_switch_does_not() {
    let t = Tree::new();
    t.role("cc/agents/a.md", "one", "");
    let mut c = t.launch();
    t.role("cc/agents/b.md", "two", "");
    assert_eq!(names(&c), ["one"]);
    assert!(!c.disabled(&t.fs, "one"));
    t.write(
        "user/settings.json",
        r#"{"agents":{"one":{"enabled":false}}}"#,
    );
    assert!(c.disabled(&t.fs, "one"));
    c.refresh(&t.fs);
    assert_eq!(names(&c), ["two"]);
    // Settings that cannot be read could hold a new switch.
    for text in ["{", r#"{"agents":[]}"#] {
        t.write("user/settings.json", text);
        assert!(c.disabled(&t.fs, "two"), "{text}");
        c.refresh(&t.fs);
        assert!(names(&c).is_empty(), "{text}");
        t.write("user/settings.json", "{}");
        c.refresh(&t.fs);
        assert_eq!(names(&c), ["one", "two"]);
    }
}

#[test]
fn a_version_covers_the_header_and_the_body() {
    let t = Tree::new();
    let file = t.role("cc/agents/a.md", "one", "");
    let role = t.launch().get("one").unwrap().clone();
    assert_eq!(role.body(&t.fs).unwrap(), "Body.\n");
    let text = fs::read_to_string(&file).unwrap();
    for changed in [text.replace("Does", "Did"), text.replace("Body", "Other")] {
        fs::write(&file, changed).unwrap();
        assert!(role.body(&t.fs).is_err());
        assert_ne!(t.launch().get("one").unwrap().version, role.version);
    }
    fs::write(&file, &text).unwrap();
    assert_eq!(t.launch().get("one").unwrap().version, role.version);
    fs::remove_file(&file).unwrap();
    assert!(role.body(&t.fs).is_err());
    let elsewhere = t.write("elsewhere.md", &text);
    symlink(elsewhere, &file).unwrap();
    assert!(role.body(&t.fs).is_err());
}

#[test]
fn a_file_over_the_size_limits_is_withheld() {
    let t = Tree::new();
    let file = t.role(
        "cc/agents/a.md",
        "one",
        &format!("x: {}", "y".repeat(70_000)),
    );
    let c = t.launch();
    assert!(names(&c).is_empty());
    assert!(why(&c, &file).contains("64 KiB"));
    let mut text = "---\nname: one\ndescription: D.\n---\n".to_owned();
    text.push_str(&"b".repeat(MAX_INSTRUCTION_BYTES));
    fs::write(&file, text).unwrap();
    let c = t.launch();
    assert!(names(&c).is_empty());
    assert_ne!(why(&c, &file), "");
}
