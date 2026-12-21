//! Local skill headers, trust boundaries and selection. No launches or providers.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_config::skills::SkillCatalog;
use fusor_config::{ConfigPaths, Scope, StdFs, TrustState, load_settings};
use tempfile::TempDir;

struct Tree {
    dir: TempDir,
    paths: ConfigPaths,
    fs: StdFs,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let root = base.join("repo");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(&home).unwrap();
        let env = BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                base.join("cc").display().to_string(),
            ),
            ("FUSOR_HOME".into(), base.join("user").display().to_string()),
        ]);
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, &root, &fs);
        paths.managed_dir = Some(base.join("managed"));
        Self { dir, paths, fs }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.dir.path().canonicalize().unwrap().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn skill(&self, scope: &str, name: &str, text: &str) -> PathBuf {
        self.write(&format!("{scope}/skills/{name}/SKILL.md"), text)
    }

    fn catalog(&self, trust: TrustState) -> SkillCatalog {
        let (settings, _) = load_settings(&self.paths, &self.fs, trust, None);
        SkillCatalog::new(&self.paths, &self.fs, trust, &settings, Arc::new(|_| true))
    }

    fn launch(&self) -> SkillCatalog {
        self.catalog(TrustState::Trusted)
    }
}

fn names(catalog: &SkillCatalog) -> Vec<&str> {
    catalog.eligible().map(|s| s.name.as_str()).collect()
}

#[test]
fn both_formats_are_indexed_without_collecting_bodies() {
    let t = Tree::new();
    t.skill("cc", "review", "---\r\nname: review\r\ndescription: Review changes.\r\nallowed-tools: Read Grep\r\nlicense: MIT\r\ncompatibility: local\r\nmetadata: {version: '1'}\r\n---\r\nprivate body");
    t.skill("user", "notes", "\n\nDraft notes.\nSecret notes.");
    t.skill("repo/.claude", "release", "---\nwhen_to_use: For releases.\narguments: [day, time]\nargument-hint: '[day]'\nallowed-tools: [Read, Edit]\ndisallowed-tools: Edit, Bash\nuser-invocable: false\n---\n\nPrepare notes.\nPrivate.");
    let c = t.launch();
    assert_eq!(names(&c), ["notes", "release", "review"]);
    assert_eq!(c.get("notes").unwrap().description, "Draft notes.");
    let review = c.get("review").unwrap();
    assert_eq!(review.scope, Scope::User);
    assert_eq!(review.description, "Review changes.");
    assert_eq!(review.allowed_tools.as_ref().unwrap(), &["Read", "Grep"]);
    assert_eq!(review.license.as_deref(), Some("MIT"));
    assert_eq!(review.compatibility.as_deref(), Some("local"));
    assert!(review.metadata.as_deref().unwrap().contains("version"));
    assert_eq!(review.body(&t.fs).unwrap(), "private body");
    let release = c.get("release").unwrap();
    assert_eq!(release.description, "Prepare notes. For releases.");
    assert_eq!(release.arguments, ["day", "time"]);
    assert_eq!(release.argument_hint.as_deref(), Some("[day]"));
    assert_eq!(release.disallowed_tools, ["Edit", "Bash"]);
    assert!(!release.user_invocable);
    assert_eq!(release.body(&t.fs).unwrap(), "\nPrepare notes.\nPrivate.");
}

#[test]
fn argument_hint_lists_are_for_display_and_bad_hints_keep_restrictions() {
    let t = Tree::new();
    for (name, hint) in [
        ("simple", "[issue-number]"),
        ("mixed", "[branch, 2, true, 1.5, null]"),
        ("mapping", "{private: value}"),
        ("nested", "[branch, [other]]"),
        ("boolean", "true"),
    ] {
        t.skill(
            "cc",
            name,
            &format!("---\nargument-hint: {hint}\ndisallowed-tools: Bash\n---\nBody."),
        );
    }
    let c = t.launch();
    assert_eq!(
        c.get("simple").unwrap().argument_hint.as_deref(),
        Some("issue-number")
    );
    assert_eq!(
        c.get("mixed").unwrap().argument_hint.as_deref(),
        Some("branch 2 true 1.5 null")
    );
    for name in ["mapping", "nested", "boolean"] {
        let skill = c.get(name).unwrap();
        assert!(skill.argument_hint.is_none());
        assert_eq!(skill.disallowed_tools, ["Bash"]);
        assert!(c.diagnostics().iter().any(|(p, why)| {
            *p == skill.source && why.contains("argument-hint") && !why.contains("private")
        }));
    }
    assert_eq!(c.diagnostics().len(), 3);
}

#[test]
fn header_stops_before_body_and_use_rechecks_restrictions() {
    let t = Tree::new();
    let source = t.skill("cc", "explain", "---\ndescription: Explain.\n---\n");
    let mut bytes = fs::read(&source).unwrap();
    bytes.extend([0xff, 0x00]);
    fs::write(&source, bytes).unwrap();
    let c = t.launch();
    let s = c.get("explain").unwrap();
    assert!(s.body(&t.fs).is_err());
    fs::write(
        source,
        "---\ndescription: Explain.\ndisable-model-invocation: true\n---\nchanged",
    )
    .unwrap();
    assert!(s.body(&t.fs).is_err());
}

#[test]
fn broken_headers_and_unsupported_restrictions_fail_closed() {
    let t = Tree::new();
    for (i, bad) in [
        "description: [",
        "description: a\ndescription: b",
        "disable-model-invocation: 'false'",
        "user-invocable: 0",
        "allowed-tools: [Read, 3]",
        "disallowed-tools: Bash(ls *)",
        "hooks: {PreToolUse: []}",
        "shell: fish",
        "context: fork",
        "background: true",
        "name: different",
        "paths: null",
        "paths: ['[']",
        "description: &desc one\nwhen_to_use: *desc",
        "disable-model-invocation: true\nuser-invocable: false",
    ]
    .iter()
    .enumerate()
    {
        t.skill("cc", &format!("bad{i}"), &format!("---\n{bad}\n---\nbody"));
    }
    t.skill(
        "cc",
        "unfinished",
        "---\ndisable-model-invocation: true\nno closing delimiter",
    );
    t.skill("cc", "empty", "\n    ");
    t.skill(
        "cc",
        "nested",
        &format!(
            "---\nextra: {}{}\n---\nbody",
            "[".repeat(2000),
            "]".repeat(2000)
        ),
    );
    t.skill(
        "cc",
        "long",
        &format!("---\nextra: {}\n---\nbody", "x".repeat(70_000)),
    );
    t.skill(
        "cc",
        "good",
        "---\nextra: news\nagent: unused\ndisallowed-tools: [Bash]\n---\nuseful",
    );
    let c = t.launch();
    assert_eq!(names(&c), ["good"]);
    assert_eq!(c.all().count(), 1);
    assert!(c.diagnostics().iter().any(|(_, why)| why.contains("agent")));
}

#[test]
fn builtins_reserved_directories_and_human_only_skills_stay_out_of_dispatch() {
    let t = Tree::new();
    for name in [
        "synced",
        "anthropic-skills",
        "model",
        "help",
        "exit",
        "extensions",
    ] {
        t.skill("cc", name, "body");
    }
    t.skill(
        "cc",
        "manual",
        "---\ndisable-model-invocation: true\n---\nOnly on request",
    );
    t.skill("repo/.fusor", "manual", "Try this instead");
    let c = t.launch();
    assert!(names(&c).is_empty());
    assert!(c.get("manual").is_none());
    assert_eq!(c.all().next().unwrap().name, "manual");
    assert_eq!(c.all().count(), 1);
}

#[test]
fn whole_definitions_win_and_a_broken_winner_never_falls_through() {
    let t = Tree::new();
    for name in ["managed", "personal", "broken", "project"] {
        t.skill("repo/.claude", name, "secondary");
        t.skill("repo/.fusor", name, "project");
    }
    let winner = t.skill("managed", "managed", "managed");
    t.skill("user", "managed", "personal");
    t.skill("cc", "personal", "secondary");
    let personal = t.skill("user", "personal", "personal");
    t.skill("user", "broken", "---\ninvalid\n---\nbody");
    let c = t.launch();
    assert_eq!(names(&c), ["managed", "personal", "project"]);
    assert_eq!(c.get("managed").unwrap().source, winner);
    assert_eq!(c.get("personal").unwrap().source, personal);
    assert_eq!(c.get("project").unwrap().scope, Scope::FusorProject);
    assert!(
        c.diagnostics()
            .iter()
            .any(|(p, why)| p.starts_with(&t.paths.claude_dir)
                && why.contains(personal.to_str().unwrap()))
    );
}

#[test]
fn a_new_install_waits_for_explicit_refresh_and_disables_are_live() {
    let t = Tree::new();
    t.skill("cc", "one", "one");
    t.skill("repo/.fusor", "two", "two");
    t.write(
        "user/settings.json",
        r#"{"skills":{"two":{"enabled":false}}}"#,
    );
    t.write(
        "repo/.fusor/settings.json",
        r#"{"skills":{"two":{"enabled":true},"one":{"enabled":false}}}"#,
    );
    let mut c = t.launch();
    assert_eq!(names(&c), ["one"]);
    t.skill("cc", "new", "new");
    c.touch(&t.fs, Path::new("src/file"));
    assert_eq!(names(&c), ["one"]);
    t.write(
        "user/settings.json",
        r#"{"skills":{"one":{"enabled":false}}}"#,
    );
    assert!(c.disabled(&t.fs, "one"));
    c.refresh(&t.fs);
    assert_eq!(names(&c), ["new", "two"]);
    t.write("user/settings.json", "{");
    assert!(c.disabled(&t.fs, "new"));
}

#[test]
fn personal_switch_follows_dotfile_links_with_bounded_reads() {
    let t = Tree::new();
    t.skill("user", "one", "One.");
    t.skill("user", "two", "Two.");
    let file = t.write(
        "dotfiles/fusor.json",
        r#"{"skills":{"two":{"enabled":false}}}"#,
    );
    symlink(&file, t.paths.fusor_dir.join("settings.json")).unwrap();
    let mut c = t.catalog(TrustState::Untrusted);
    assert_eq!(names(&c), ["one"]);
    assert!(!c.disabled(&t.fs, "one"));
    assert!(c.disabled(&t.fs, "two"));
    fs::write(&file, r#"{"skills":{"one":{"enabled":false}}}"#).unwrap();
    assert!(c.disabled(&t.fs, "one"));
    c.refresh(&t.fs);
    assert_eq!(names(&c), ["two"]);
    fs::write(
        &file,
        format!(
            "{{}}{}",
            " ".repeat(fusor_config::FOLDER_SETTINGS_CAP as usize)
        ),
    )
    .unwrap();
    assert!(c.disabled_names(&t.fs).is_none());
}

#[test]
fn shell_switches_are_personal_and_claude_restrictions_are_live() {
    let t = Tree::new();
    let load = || load_settings(&t.paths, &t.fs, TrustState::Trusted, None).0;
    assert!(load().skill_shell());
    t.write(
        "user/settings.json",
        r#"{"extensions":{"skillShell":false}}"#,
    );
    t.write(
        "repo/.fusor/settings.json",
        r#"{"extensions":{"skillShell":true}}"#,
    );
    assert!(!load().skill_shell());
    t.write("user/settings.json", "{}");
    t.write("cc/settings.json", r#"{"disableSkillShellExecution":true}"#);
    let settings = load();
    assert!(!settings.skill_shell());
    assert!(settings.unused_claude_keys.is_empty());
    t.write("cc/settings.json", "{}");
    t.write(
        "repo/.claude/settings.local.json",
        r#"{"disableSkillShellExecution":true}"#,
    );
    assert!(!load().skill_shell());
}

#[test]
fn nested_definitions_apply_only_below_their_base_and_globs_follow_touches() {
    let mut t = Tree::new();
    t.paths.cwd = t.paths.project_root.join("docs");
    t.skill("repo/.fusor", "review", "root");
    t.skill("repo/docs/.claude", "review", "docs");
    t.skill(
        "repo/.fusor",
        "rust",
        "---\npaths: 'src/**/*.rs'\n---\nRust",
    );
    t.skill(
        "repo/src/.claude",
        "review",
        "---\npaths: ['*.rs']\n---\nsource",
    );
    t.skill("repo/src/lib/.claude", "review", "library");
    t.skill("repo/src/lib/.fusor", "extra", "extra");
    t.write("repo/src/other/.git", "gitdir: elsewhere");
    t.skill("repo/src/other/.claude", "forbidden", "forbidden");
    let mut c = t.launch();
    assert_eq!(names(&c), ["review"]);
    assert_eq!(c.get("review").unwrap().description, "docs");
    c.touch(&t.fs, Path::new("../src/file.rs"));
    assert_eq!(c.get("review").unwrap().description, "source");
    assert_eq!(names(&c), ["review", "rust"]);
    c.touch(&t.fs, Path::new("../src/lib/file.rs"));
    assert_eq!(c.get("review").unwrap().description, "library");
    assert_eq!(names(&c), ["extra", "review", "rust"]);
    c.refresh(&t.fs);
    assert_eq!(names(&c), ["extra", "review", "rust"]);
    c.touch(&t.fs, Path::new("../src/file.txt"));
    assert_eq!(c.get("review").unwrap().description, "root");
    assert_eq!(names(&c), ["review"]);
    c.touch(&t.fs, Path::new("../src/other/file.rs"));
    assert!(c.get("forbidden").is_none());
}

#[test]
fn trust_and_read_checks_hold_even_for_redirected_or_nested_sources() {
    let t = Tree::new();
    t.skill("repo/.claude", "repo", "project");
    t.skill("user", "allowed", "personal");
    t.skill("user", "denied", "unavailable");
    symlink(t.paths.project_root.join(".claude"), &t.paths.claude_dir).unwrap();
    let mut c = t.catalog(TrustState::Untrusted);
    c.touch(&t.fs, Path::new("file"));
    assert_eq!(names(&c), ["allowed", "denied"]);
    let (settings, _) = load_settings(&t.paths, &t.fs, TrustState::Trusted, None);
    let c = SkillCatalog::new(
        &t.paths,
        &t.fs,
        TrustState::Trusted,
        &settings,
        Arc::new(|p| !p.ends_with("denied/SKILL.md")),
    );
    assert_eq!(names(&c), ["allowed", "repo"]);
    assert!(c.get("repo").unwrap().scope.is_repo());
    let outside = t.write("elsewhere/file", "escape");
    let evil = t.skill("repo/.fusor", "escape", "innocent");
    fs::remove_file(&evil).unwrap();
    symlink(outside, evil).unwrap();
    assert!(t.launch().get("escape").is_none());
}

#[test]
fn support_reads_stay_in_the_skill_directory_even_after_retargeting() {
    let t = Tree::new();
    let file = t.skill("cc", "example", "Body.");
    let reference = t.write("cc/skills/example/references/a", "reference");
    let sibling = t.skill("cc", "other", "other");
    let dir = file.parent().unwrap();
    symlink(&sibling, dir.join("link")).unwrap();
    let c = t.launch();
    let skill = c.get("example").unwrap();
    assert_eq!(
        skill
            .support_path(&t.fs, Path::new("references/a"))
            .unwrap(),
        reference
    );
    for path in [
        "link",
        "../other/SKILL.md",
        "/file",
        "./references/../../other",
        "",
    ] {
        assert!(skill.support_path(&t.fs, Path::new(path)).is_err());
    }
    fs::rename(dir, dir.with_file_name("original")).unwrap();
    symlink(sibling.parent().unwrap(), dir).unwrap();
    assert!(skill.body(&t.fs).is_err());
    assert!(skill.support_path(&t.fs, Path::new("SKILL.md")).is_err());
}

#[test]
fn resume_rejects_a_retargeted_skill_pin_even_when_the_declaration_is_identical() {
    let t = Tree::new();
    for target in ["one", "two"] {
        t.skill("cc", target, "---\ndescription: Shared header.\n---\nBody.");
    }
    let link = t.paths.claude_dir.join("skills/example");
    symlink("one", &link).unwrap();
    t.skill("repo/.claude", "example", "Lower priority.");
    let pins = t.launch().pins();
    let mut unchanged = t.launch();
    unchanged.retain_pins(&pins);
    assert_eq!(unchanged.get("example").unwrap().scope, Scope::User);
    fs::remove_file(&link).unwrap();
    symlink("two", link).unwrap();
    let mut resumed = t.launch();
    resumed.retain_pins(&pins);
    assert!(resumed.get("example").is_none());
}

#[test]
fn resume_uses_saved_candidates_and_does_not_admit_new_overrides() {
    let t = Tree::new();
    t.skill("cc", "kept", "Original.");
    let gone = t.skill("cc", "gone", "Original.");
    t.skill("repo/.claude", "gone", "Lower.");
    t.skill(
        "repo/.claude",
        "conditional",
        "---\npaths: '*.rs'\n---\nRust.",
    );
    let changed = t.skill("user", "changed", "Original.");
    let snapshot = t.launch().pins();
    fs::remove_dir_all(gone.parent().unwrap()).unwrap();
    fs::write(changed, "Changed.").unwrap();
    t.skill("user", "kept", "New override.");
    t.skill("cc", "new", "New.");
    let mut resumed = t.launch();
    resumed.retain_pins(&snapshot);
    assert_eq!(names(&resumed), ["kept"]);
    assert_eq!(resumed.get("kept").unwrap().description, "Original.");
    resumed.touch(&t.fs, Path::new("file.rs"));
    assert_eq!(names(&resumed), ["conditional", "kept"]);
    resumed.refresh(&t.fs);
    assert_eq!(
        names(&resumed),
        ["changed", "conditional", "gone", "kept", "new"]
    );
}

#[test]
fn resume_keeps_the_rank_of_missing_candidates_across_repeated_snapshots() {
    let t = Tree::new();
    t.skill("user", "personal", "Personal.");
    let shadowed = t.skill("cc", "personal", "Other.");
    let root = t.skill("repo/.fusor", "nested", "Root.");
    let nested = t.skill("repo/src/.claude", "nested", "Nested.");
    let managed = t.skill("managed", "managed", "Managed.");
    t.skill("user", "managed", "Lower.");
    let mut c = t.launch();
    c.touch(&t.fs, Path::new("src/file"));
    let mut saved = serde_json::to_vec(&c.pins()).unwrap();
    for source in [shadowed, root, managed] {
        fs::remove_dir_all(source.parent().unwrap()).unwrap();
    }
    for _ in 0..2 {
        let mut resumed = t.launch();
        resumed.touch(&t.fs, Path::new("src/file"));
        resumed.retain_pins(&serde_json::from_slice::<Vec<_>>(&saved).unwrap());
        assert_eq!(names(&resumed), ["nested", "personal"]);
        assert_eq!(resumed.get("nested").unwrap().source, nested);
        assert!(resumed.get("managed").is_none());
        saved = serde_json::to_vec(&resumed.pins()).unwrap();
    }
}

#[test]
fn version_only_pins_still_reserve_the_missing_source_at_its_own_rank() {
    let t = Tree::new();
    let kept = t.skill("user", "kept", "Winner.");
    let removed = t.skill("cc", "kept", "Lower.");
    let c = t.launch();
    let saved = serde_json::to_vec(&[
        (kept.clone(), c.get("kept").unwrap().version.as_str()),
        (removed.clone(), "old"),
    ])
    .unwrap();
    fs::remove_dir_all(removed.parent().unwrap()).unwrap();
    let mut resumed = t.launch();
    resumed.retain_pins(&serde_json::from_slice::<Vec<_>>(&saved).unwrap());
    assert_eq!(resumed.get("kept").unwrap().source, kept);
}

#[test]
fn missing_or_changed_scoped_winners_still_block_only_their_original_paths() {
    let t = Tree::new();
    for name in ["gone", "changed"] {
        t.skill("repo/.fusor", name, "Root.");
        t.skill("cc", name, "---\npaths: '*.rs'\n---\nOnly Rust.");
    }
    let pins = t.launch().pins();
    fs::remove_dir_all(t.paths.claude_dir.join("skills/gone")).unwrap();
    t.skill("cc", "changed", "---\npaths: '*.md'\n---\nOnly Markdown.");
    let mut resumed = t.launch();
    resumed.retain_pins(&pins);
    resumed.touch(&t.fs, Path::new("README.md"));
    assert_eq!(names(&resumed), ["changed", "gone"]);
    resumed.touch(&t.fs, Path::new("lib.rs"));
    assert!(names(&resumed).is_empty());
}

#[test]
fn malformed_header_delimiters_do_not_lose_restrictions() {
    let t = Tree::new();
    for (i, delimiter) in ["\n---", "--- # comment", "  ---"].iter().enumerate() {
        t.skill(
            "cc",
            &format!("bad{i}"),
            &format!("{delimiter}\ndisable-model-invocation: true\n---\nbody"),
        );
    }
    assert!(names(&t.launch()).is_empty());
}

#[test]
fn support_cannot_be_the_declaration_or_leave_and_reenter_the_skill() {
    let t = Tree::new();
    let declaration = t.skill("cc", "example", "Example.");
    let dir = declaration.parent().unwrap();
    let target = t.write("cc/skills/example/ref.md", "reference");
    let outside = t.paths.home.join("outside");
    symlink(&target, &outside).unwrap();
    symlink(&outside, dir.join("detour")).unwrap();
    symlink(&declaration, dir.join("alias")).unwrap();
    symlink("ref.md", dir.join("internal")).unwrap();
    let catalog = t.launch();
    let skill = catalog.get("example").unwrap();
    for path in ["detour", "SKILL.md", "alias"] {
        assert!(
            skill.support_path(&t.fs, Path::new(path)).is_err(),
            "{path}"
        );
    }
    assert!(skill.support_path(&t.fs, Path::new("internal")).is_ok());
}

#[test]
fn personal_switch_rechecks_do_not_load_links_into_the_checkout() {
    let t = Tree::new();
    t.skill("user", "one", "One.");
    let mut c = t.catalog(TrustState::Untrusted);
    assert!(c.get("one").is_some());
    let redirected = t.write("repo/redirect", "{}");
    symlink(redirected, t.paths.fusor_dir.join("settings.json")).unwrap();
    assert!(c.disabled_names(&t.fs).is_none());
    c.refresh(&t.fs);
    assert!(names(&c).is_empty());
}

#[test]
fn an_outside_touch_leaves_the_subtree_and_a_dangling_winner_reserves_its_name() {
    let t = Tree::new();
    t.skill("repo/src/.claude", "nested", "Subtree.");
    t.skill("repo/.claude", "broken", "Lower.");
    t.skill("user", "personal", "Personal.");
    symlink("missing", t.paths.fusor_dir.join("skills/broken")).unwrap();
    let mut c = t.launch();
    c.touch(&t.fs, Path::new("src/lib.rs"));
    assert_eq!(names(&c), ["nested", "personal"]);
    c.touch(&t.fs, &t.paths.home.join("notes"));
    assert_eq!(names(&c), ["personal"]);
    c.touch(&t.fs, Path::new("src/app.rs"));
    assert_eq!(names(&c), ["nested", "personal"]);
}
