//! Settings loading: precedence, merge, the repo-trust boundary and the credential guard.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use fusor_config::{
    ConfigPaths, KeyRef, LaunchBanner, NEVER_READ, ParseReport, ReadFs, RecordingFs,
    SandboxSettings, Scope, StdFs, TrustState, load_settings, load_settings_with_personal,
    read_imports, read_imports_with_rejections,
};
use fusor_protocol::{AgentRole, Effort};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A temp tree with a home (`~/.claude`, `~/.fusor`), a managed dir and a git repo.
struct Tree {
    _dir: TempDir,
    home: PathBuf,
    managed: PathBuf,
    repo: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let managed = root.join("managed");
        let repo = root.join("repo");
        for d in [
            home.join(".claude"),
            home.join(".fusor"),
            managed.clone(),
            repo.join(".git"),
            repo.join(".claude"),
            repo.join(".fusor"),
        ] {
            fs::create_dir_all(d).unwrap();
        }
        Self {
            _dir: dir,
            home,
            managed,
            repo,
        }
    }

    fn paths(&self) -> ConfigPaths {
        ConfigPaths {
            home: self.home.clone(),
            claude_dir: self.home.join(".claude"),
            fusor_dir: self.home.join(".fusor"),
            managed_dir: Some(self.managed.clone()),
            cwd: self.repo.clone(),
            project_root: self.repo.clone(),
            tasks_dir: self.home.join(".local/state/fusor/tasks"),
        }
    }

    fn user(&self) -> PathBuf {
        self.home.join(".claude/settings.json")
    }
    fn fusor_user(&self) -> PathBuf {
        self.home.join(".fusor/settings.json")
    }
    fn project(&self) -> PathBuf {
        self.repo.join(".claude/settings.json")
    }
    fn local(&self) -> PathBuf {
        self.repo.join(".claude/settings.local.json")
    }
    fn fusor_project(&self) -> PathBuf {
        self.repo.join(".fusor/settings.json")
    }
    fn fusor_local(&self) -> PathBuf {
        self.repo.join(".fusor/settings.local.json")
    }
    fn managed_file(&self) -> PathBuf {
        self.managed.join("managed-settings.json")
    }
    fn flag(&self) -> PathBuf {
        self.home.join("flag/settings.json")
    }
}

fn write(path: &Path, value: Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
}

fn std_fs() -> StdFs {
    StdFs::new(&BTreeMap::new())
}

fn load(
    tree: &Tree,
    flag: Option<&Path>,
) -> (fusor_config::MergedSettings, fusor_config::ParseReport) {
    load_settings(&tree.paths(), &std_fs(), TrustState::Trusted, flag)
}

fn key(file: &Path, pointer: &str) -> KeyRef {
    KeyRef {
        file: file.to_path_buf(),
        pointer: pointer.to_string(),
    }
}

#[test]
fn attribution_imports_only_personal_claude_opt_outs() {
    let t = Tree::new();
    let all_off = json!({"includeCoAuthoredBy":false,"attribution":{"commit":"","pr":""}});
    for file in [t.user(), t.fusor_user(), t.project(), t.local()] {
        write(&file, all_off.clone());
    }
    let imports = || read_imports(&t.paths(), &std_fs(), TrustState::Trusted);
    assert_eq!(
        imports(),
        BTreeMap::from([(Scope::User, all_off.as_object().unwrap().clone())])
    );
    write(
        &t.user(),
        json!({"includeCoAuthoredBy":true,"attribution":{
            "commit":"Co-Authored-By: Other <other@example.com>","pr":"","sessionUrl":""
        }}),
    );
    assert_eq!(
        imports()[&Scope::User],
        *json!({"attribution":{"pr":""}}).as_object().unwrap()
    );
    write(
        &t.user(),
        json!({"includeCoAuthoredBy":"false","attribution":{"commit":false,"pr":"Other"}}),
    );
    assert!(imports().is_empty());
    // Claude Code's `attribution` outranks the deprecated switch: a custom text is no opt-out.
    write(
        &t.user(),
        json!({"includeCoAuthoredBy":false,"attribution":{"commit":"Co-Authored-By: Claude <noreply@anthropic.com>"}}),
    );
    assert!(imports().is_empty());
    for kept in [
        json!({"includeCoAuthoredBy":false}),
        json!({"includeCoAuthoredBy":false,"attribution":{"pr":"Other"}}),
    ] {
        write(&t.user(), kept);
        assert_eq!(
            imports()[&Scope::User],
            *json!({"includeCoAuthoredBy":false}).as_object().unwrap()
        );
    }
}

#[test]
fn attribution_defaults_and_independent_opt_outs() {
    let t = Tree::new();
    let default = fusor_config::Attribution::default();
    assert_eq!(
        default.commit,
        "Co-Authored-By: Fusor <noreply@fusorcode.ai>"
    );
    assert_eq!(
        default.pr,
        "🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)"
    );
    for file in [t.user(), t.project(), t.local()] {
        write(
            &file,
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":"","pr":"Other"}}),
        );
    }
    assert_eq!(load(&t, None).0.attribution(), default);
    for (field, commit, pr) in [
        ("commit", "", default.pr.as_str()),
        ("pr", default.commit.as_str(), ""),
    ] {
        write(&t.fusor_user(), json!({"attribution":{(field):""}}));
        let (settings, report) = load(&t, None);
        assert!(report.is_empty(), "{report:?}");
        assert_eq!(settings.attribution().commit, commit);
        assert_eq!(settings.attribution().pr, pr);
    }
}

#[test]
fn attribution_merges_trusted_files_flag_and_policy_per_field() {
    let t = Tree::new();
    let custom = "Co-Authored-By: Zoë <zoe@example.com>\nReviewed-by: QA";
    write(
        &t.fusor_user(),
        json!({"attribution":{"commit":"By: personal","pr":"Personal"}}),
    );
    write(
        &t.fusor_project(),
        json!({"attribution":{"commit":custom,"pr":"Shared"}}),
    );
    write(&t.fusor_local(), json!({"attribution":{"pr":"Local"}}));
    let (personal, _) = load_settings(&t.paths(), &std_fs(), TrustState::Untrusted, None);
    assert_eq!(personal.attribution().commit, "By: personal");
    assert_eq!(personal.attribution().pr, "Personal");
    let (folder, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(folder.attribution().commit, custom);
    assert_eq!(folder.attribution().pr, "Local");
    assert_eq!(
        folder.sources["/attribution/commit"],
        (Scope::FusorProject, t.fusor_project())
    );
    assert_eq!(
        folder.sources["/attribution/pr"],
        (Scope::FusorLocal, t.fusor_local())
    );
    write(&t.flag(), json!({"attribution":{"commit":"","pr":"Flag"}}));
    // Managed policy is Claude Code's file: its text names another tool.
    write(&t.managed_file(), json!({"attribution":{"pr":"Policy"}}));
    let (managed, report) = load(&t, Some(&t.flag()));
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(managed.attribution().commit, "");
    assert_eq!(managed.attribution().pr, "Flag");
    assert_eq!(
        managed.sources["/attribution/commit"],
        (Scope::Flag, t.flag())
    );
    assert_eq!(managed.sources["/attribution/pr"], (Scope::Flag, t.flag()));
    write(&t.managed_file(), json!({"attribution":{"pr":""}}));
    let (managed, report) = load(&t, Some(&t.flag()));
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(managed.attribution().pr, "");
    assert_eq!(
        managed.sources["/attribution/pr"],
        (Scope::Managed, t.managed_file())
    );
}

#[test]
fn managed_policy_honours_only_claude_opt_outs_and_they_outrank_every_file() {
    let t = Tree::new();
    let default = fusor_config::Attribution::default();
    write(
        &t.fusor_user(),
        json!({"attribution":{"commit":"By: personal","pr":"Personal"}}),
    );
    write(
        &t.fusor_local(),
        json!({"attribution":{"commit":"By: local","pr":"Local"}}),
    );
    write(
        &t.flag(),
        json!({"attribution":{"commit":"By: flag","pr":"Flag"}}),
    );
    let cases = [
        // The deprecated switch alone, or with an empty text, turns commits off.
        (json!({"includeCoAuthoredBy":false}), "", "Flag"),
        (
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":""}}),
            "",
            "Flag",
        ),
        (json!({"attribution":{"commit":"","pr":""}}), "", ""),
        (
            json!({"attribution":{"pr":"","sessionUrl":""}}),
            "By: flag",
            "",
        ),
        // A text, even beside the deprecated switch, is Claude's and not an opt-out.
        (
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":"Co-Authored-By: Claude <noreply@anthropic.com>"}}),
            "By: flag",
            "Flag",
        ),
        (
            json!({"attribution":{"commit":"bad text","pr":"bad\nline"}}),
            "By: flag",
            "Flag",
        ),
        (
            json!({"includeCoAuthoredBy":true,"attribution":"x"}),
            "By: flag",
            "Flag",
        ),
    ];
    for (managed, commit, pr) in cases {
        write(&t.managed_file(), managed.clone());
        let (settings, report) = load(&t, Some(&t.flag()));
        assert!(report.is_empty(), "{managed}: {report:?}");
        assert_eq!(settings.attribution().commit, commit, "{managed}");
        assert_eq!(settings.attribution().pr, pr, "{managed}");
        for (field, value) in [("commit", commit), ("pr", pr)] {
            let pointer = format!("/attribution/{field}");
            let expected = if value.is_empty() {
                t.managed_file()
            } else {
                t.flag()
            };
            assert_eq!(settings.sources[&pointer].1, expected, "{managed} {field}");
        }
    }
    // Without other files, a managed text still leaves Fusor's default.
    fs::remove_file(t.flag()).unwrap();
    fs::remove_file(t.fusor_user()).unwrap();
    fs::remove_file(t.fusor_local()).unwrap();
    write(
        &t.managed_file(),
        json!({"attribution":{"commit":"Co-Authored-By: Claude <noreply@anthropic.com>","pr":"Claude"}}),
    );
    let (settings, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(settings.attribution(), default);
}

#[test]
fn an_invalid_higher_value_never_turns_attribution_back_on() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({"attribution":{"commit":"","pr":""}}),
    );
    for bad in [
        json!({"attribution":"off"}),
        json!({"attribution":{"commit":"not a trailer","pr":"two\nlines"}}),
        json!({"attribution":{"commit":false,"pr":3}}),
    ] {
        write(&t.fusor_project(), bad.clone());
        let (settings, report) = load(&t, None);
        assert_eq!(settings.attribution().commit, "", "{bad}");
        assert_eq!(settings.attribution().pr, "", "{bad}");
        assert_eq!(
            settings.sources["/attribution/commit"],
            (Scope::FusorUser, t.fusor_user())
        );
        assert!(!report.attribution_warnings.is_empty(), "{bad}");
        assert!(
            report
                .attribution_warnings
                .iter()
                .all(|(file, _)| file == &t.fusor_project())
        );
        let distinct: BTreeSet<_> = report.attribution_warnings.iter().collect();
        assert_eq!(distinct.len(), report.attribution_warnings.len());
    }
    // A valid middle file still wins over the personal one below an invalid top.
    write(&t.fusor_project(), json!({"attribution":{"pr":"Shared"}}));
    write(&t.fusor_local(), json!({"attribution":{"pr":"x\u{1b}"}}));
    let (settings, report) = load(&t, None);
    assert_eq!(settings.attribution().pr, "Shared");
    assert_eq!(report.attribution_warnings.len(), 1);
    assert_eq!(report.attribution_warnings[0].0, t.fusor_local());
}

#[test]
fn attribution_text_is_bounded_and_free_of_hidden_characters() {
    let t = Tree::new();
    let default = fusor_config::Attribution::default();
    let line = |n: usize| format!("By: {}", "x".repeat(n - 4));
    let eight = (1..=8).map(|i| format!("By-{i}: x")).collect::<Vec<_>>();
    let nine = (1..=9).map(|i| format!("By-{i}: x")).collect::<Vec<_>>();
    let pr = |n: usize| "é".repeat(n);
    for (commit, pr, valid) in [
        (eight.join("\n"), pr(200), true),
        (line(200), "Made with Fusor".into(), true),
        (nine.join("\n"), pr(200), false),
        (line(201), "Made with Fusor".into(), false),
        (format!("{}\n{}", line(10), line(201)), "ok".into(), false),
    ] {
        write(
            &t.fusor_user(),
            json!({"attribution":{"commit":commit,"pr":pr}}),
        );
        let (settings, report) = load(&t, None);
        assert_eq!(report.attribution_warnings.is_empty(), valid, "{commit}");
        let expected = if valid {
            commit.as_str()
        } else {
            default.commit.as_str()
        };
        assert_eq!(settings.attribution().commit, expected);
        assert_eq!(settings.attribution().pr, pr);
    }
    write(&t.fusor_user(), json!({"attribution":{"pr":pr(201)}}));
    let (settings, report) = load(&t, None);
    assert_eq!(settings.attribution().pr, default.pr);
    assert_eq!(report.attribution_warnings.len(), 1);
    for hidden in [
        '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}', '\u{200b}', '\u{200c}', '\u{200d}',
        '\u{2060}', '\u{feff}',
    ] {
        write(
            &t.fusor_user(),
            json!({"attribution":{
                "commit": format!("By: a{hidden}b"),
                "pr": format!("Made{hidden} with Fusor")
            }}),
        );
        let (settings, report) = load(&t, None);
        assert_eq!(settings.attribution(), default, "{:?}", hidden);
        assert_eq!(report.attribution_warnings.len(), 2, "{:?}", hidden);
    }
}

#[test]
fn attribution_keeps_distinct_trailers_in_order_without_repeating_a_line() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({"attribution":{
            "commit":"By: One\nBy: Two\nby: One  \nBy: Two\nOther: One"
        }}),
    );
    let (settings, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        settings.attribution().commit,
        "By: One\nBy: Two\nOther: One"
    );
}

#[test]
fn invalid_attribution_is_reported_and_defaults_only_that_field() {
    let t = Tree::new();
    let default = fusor_config::Attribution::default();
    write(
        &t.fusor_user(),
        json!({"attribution":{"commit":"","pr":""}}),
    );
    write(&t.fusor_local(), json!({"attribution":false}));
    let (settings, report) = load(&t, None);
    // The personal opt-outs below the invalid file still apply.
    assert_eq!(settings.attribution().commit, "");
    assert_eq!(settings.attribution().pr, "");
    assert!(
        report.attribution_warnings[0]
            .1
            .starts_with("/attribution:")
    );
    assert_eq!(
        settings.sources["/attribution/commit"],
        (Scope::FusorUser, t.fusor_user())
    );
    // With no valid value in any file, the default applies.
    fs::remove_file(t.fusor_user()).unwrap();
    for bad in [
        json!(false),
        json!(null),
        json!("no trailer"),
        json!("Bad Token: value"),
        json!(": value"),
        json!("By:no space"),
        json!("By:  "),
        json!("By: a\tb"),
        json!("By: a\r\nMore: b"),
        json!("By: a\n"),
        json!("By: a\n\nMore: b"),
        json!("By: a\nnot a trailer"),
        json!("By: text\u{7f}"),
        json!("By: text\u{2028}"),
    ] {
        write(
            &t.fusor_local(),
            json!({"attribution":{"commit":bad,"pr":"Valid"}}),
        );
        let (settings, report) = load(&t, None);
        assert_eq!(settings.attribution().commit, default.commit, "{bad}");
        assert_eq!(settings.attribution().pr, "Valid");
        assert_eq!(report.attribution_warnings.len(), 1, "{bad}");
        assert_eq!(report.attribution_warnings[0].0, t.fusor_local());
        assert!(
            report.attribution_warnings[0]
                .1
                .starts_with("/attribution/commit:")
        );
    }
    fs::remove_file(t.fusor_local()).unwrap();
    for bad in [
        json!(3),
        json!("x\ny"),
        json!("x\r"),
        json!("x\u{1b}"),
        json!("x\u{2029}"),
    ] {
        write(
            &t.flag(),
            json!({"attribution":{"commit":"By: ok","pr":bad}}),
        );
        let (settings, report) = load(&t, Some(&t.flag()));
        assert_eq!(settings.attribution().commit, "By: ok");
        assert_eq!(settings.attribution().pr, default.pr, "{bad}");
        assert!(report.attribution_warnings.iter().any(|(path, message)| path == &t.flag() && message.starts_with("/attribution/pr:")));
    }
}

#[test]
fn import_candidates_are_bounded_by_trust_type_and_scope() {
    let t = Tree::new();
    let env = json!({
        "ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-opus-5-5[1m]",
        "ANTHROPIC_DEFAULT_FABLE_MODEL":"claude-fable-5-1",
        "ANTHROPIC_DEFAULT_SONNET_MODEL":"claude-sonnet-5-5",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude-haiku-5-5",
    });
    let mut inputs = json!({
        "model":"best", "effortLevel":"xhigh", "autoCompactEnabled":false,
        "autoCompactWindow":180000, "maxBudgetUsd":"invalid", "env":env,
    });
    let personal = inputs.clone();
    inputs["env"]["ANTHROPIC_API_KEY"] = json!("sk-ant-test-key");
    inputs["env"]["ANTHROPIC_DEFAULT_OTHER_MODEL"] = json!("haiku");
    inputs["hooks"] = json!({"command":"ignored"});
    inputs["permissions"] = json!({"allow":["Read"]});
    inputs["pairEffort"] = json!("max");
    for path in [
        t.user(),
        t.fusor_user(),
        t.local(),
        t.project(),
        t.fusor_project(),
    ] {
        write(&path, inputs.clone());
    }
    let fs = RecordingFs::new(std_fs());
    let own = read_imports(&t.paths(), &fs, TrustState::Untrusted);
    assert_eq!(own.len(), 2);
    assert_eq!(own[&Scope::User], *personal.as_object().unwrap());
    assert_eq!(
        own[&Scope::FusorUser],
        *json!({"env":env}).as_object().unwrap()
    );
    assert!(fs.touched().iter().all(|p| !p.starts_with(&t.repo)));
    let all = read_imports(&t.paths(), &fs, TrustState::Trusted);
    assert_eq!(all.len(), 4);
    for scope in [Scope::Local, Scope::Project] {
        assert_eq!(
            all[&scope],
            *json!({
                "model":"best", "effortLevel":"xhigh",
                "autoCompactEnabled":false, "autoCompactWindow":180000
            })
            .as_object()
            .unwrap()
        );
    }
    let invalid = json!({
        "model":true, "effortLevel":0, "autoCompactEnabled":"no",
        "autoCompactWindow":"big", "env":{
            "ANTHROPIC_DEFAULT_OPUS_MODEL":2,
            "ANTHROPIC_DEFAULT_SONNET_MODEL":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude-nested"},
            "ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude invalid",
            "ANTHROPIC_DEFAULT_FABLE_MODEL":"claude-\ninvalid"
        }
    });
    for f in [t.user(), t.fusor_user(), t.local(), t.project()] {
        write(&f, invalid.clone());
    }
    assert!(read_imports(&t.paths(), &fs, TrustState::Trusted).is_empty());
}

#[test]
fn alias_ids_keep_colons_and_slashes_in_imports_and_personal_settings() {
    const OPUS: &str = "ANTHROPIC_DEFAULT_OPUS_MODEL";
    let t = Tree::new();
    for id in [
        "us.anthropic.claude-opus-5-5-v1:0",
        "custom/claude-opus-5-5",
    ] {
        write(&t.user(), json!({"env":{OPUS:id}}));
        write(
            &t.fusor_user(),
            json!({"env":{OPUS:id},"modelAliases":{"opus":id}}),
        );
        let imports = read_imports(&t.paths(), &std_fs(), TrustState::Untrusted);
        for scope in [Scope::User, Scope::FusorUser] {
            assert_eq!(imports[&scope]["env"][OPUS], id);
        }
        let (settings, report) = load(&t, None);
        assert!(report.is_empty(), "{report:?}");
        assert_eq!(settings.user_env(OPUS).as_deref(), Some(id));
    }
}

#[test]
fn rejected_aliases_name_only_nonempty_personal_overrides_that_could_change_a_model() {
    let t = Tree::new();
    let env = json!({"env":{
        "ANTHROPIC_DEFAULT_OPUS_MODEL":"bad id",
        "ANTHROPIC_DEFAULT_SONNET_MODEL":"bad\u{1b}id",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL":"",
        "ANTHROPIC_DEFAULT_FABLE_MODEL":false,
        "OTHER":"unrelated setting"
    }});
    for path in [t.fusor_user(), t.user(), t.project(), t.local()] {
        write(&path, env.clone());
    }
    let (imports, refused) =
        read_imports_with_rejections(&t.paths(), &std_fs(), TrustState::Trusted);
    assert!(imports.is_empty());
    assert_eq!(refused.len(), 4);
    for scope in [Scope::FusorUser, Scope::User] {
        for var in [
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
        ] {
            assert!(refused.contains(&(scope, var.into())));
        }
    }
}

#[test]
fn transient_defaults_match_a_save_and_keep_unreadable_auth_closed() {
    let t = Tree::new();
    let proposal = json!({
        "modelAliases":{"opus":"claude-opus-5-5"},
        "lead":{"model":"opus"}, "autoCompactEnabled":false, "pairEffort":"high",
        "importedFolders":{(t.repo.to_str().unwrap()):{"effortLevel":"low"}}
    });
    write(&t.fusor_project(), json!({"autoCompactEnabled":true}));
    write(
        &t.user(),
        json!({"permissions":{"ask":["Edit"]},"effortLevel":"medium"}),
    );
    let transient = || {
        load_settings_with_personal(
            &t.paths(),
            &std_fs(),
            TrustState::Trusted,
            None,
            proposal.as_object().unwrap().clone(),
        )
    };
    let preview = transient();
    assert!(!t.fusor_user().exists());
    write(&t.fusor_user(), proposal.clone());
    assert_eq!(load(&t, None).0, preview);

    fs::write(t.fusor_user(), "{").unwrap();
    let fallback = transient();
    assert_eq!(fallback.lead_choice().unwrap().value, "opus");
    assert_eq!(
        fallback.openai_settings(),
        load(&t, None).0.openai_settings()
    );
    assert_eq!(fs::read(t.fusor_user()).unwrap(), b"{");
}

#[test]
fn precedence_is_managed_flag_local_project_user() {
    let t = Tree::new();
    let files = [
        (t.managed_file(), "managed"),
        (t.flag(), "flag"),
        (t.fusor_local(), "local"),
        (t.fusor_project(), "project"),
        (t.fusor_user(), "user"),
    ];
    for (path, model) in &files {
        write(path, json!({ "model": model }));
    }
    let scopes = [
        Scope::Managed,
        Scope::Flag,
        Scope::FusorLocal,
        Scope::FusorProject,
        Scope::FusorUser,
    ];
    for (i, (path, model)) in files.iter().enumerate() {
        let flag = t.flag();
        let flag = flag.exists().then_some(flag.as_path());
        let (merged, report) = load(&t, flag);
        assert!(report.is_empty(), "{report:?}");
        assert_eq!(merged.model().as_deref(), Some(*model));
        assert_eq!(merged.sources["/model"], (scopes[i], path.clone()));
        fs::remove_file(path).unwrap();
    }
    let (merged, report) = load(&t, None);
    assert_eq!(merged.model(), None);
    assert!(report.is_empty(), "{report:?}");

    // A named --settings file that is missing is reported.
    let (_, report) = load(&t, Some(&t.flag()));
    assert_eq!(report.file_errors.len(), 1);
    assert_eq!(report.file_errors[0].0, t.flag());
}

#[test]
fn managed_drop_ins_merge_in_name_order_over_the_base_file() {
    let t = Tree::new();
    write(
        &t.managed_file(),
        json!({ "model": "base", "effortLevel": "low" }),
    );
    write(
        &t.managed.join("managed-settings.d/20-b.json"),
        json!({ "model": "b" }),
    );
    write(
        &t.managed.join("managed-settings.d/10-a.json"),
        json!({ "model": "a", "permissions": { "deny": ["Read(./x)"] } }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(merged.model().as_deref(), Some("b"));
    assert_eq!(merged.effort(), Some(Effort::Low));
    assert_eq!(merged.permissions().deny[0].0, "Read(./x)");
}

#[test]
fn fusor_layer_beats_claude_layer_at_same_scope() {
    let t = Tree::new();
    write(&t.fusor_user(), json!({ "model": "a" }));
    write(&t.user(), json!({ "model": "b" }));
    let (merged, _) = load(&t, None);
    assert_eq!(merged.model().as_deref(), Some("a"));
    assert_eq!(merged.sources["/model"].0, Scope::FusorUser);

    write(&t.fusor_project(), json!({ "model": "c" }));
    write(&t.project(), json!({ "model": "d" }));
    let (merged, _) = load(&t, None);
    assert_eq!(merged.model().as_deref(), Some("c"));
    assert_eq!(merged.sources["/model"].0, Scope::FusorProject);
}

#[test]
fn fusor_choices_are_resolved_per_file_before_merging() {
    let t = Tree::new();
    let layers = [
        (t.managed.join("managed-settings.d/10.json"), Scope::Managed),
        (t.managed_file(), Scope::Managed),
        (t.flag(), Scope::Flag),
        (t.fusor_local(), Scope::FusorLocal),
        (t.fusor_project(), Scope::FusorProject),
        (t.fusor_user(), Scope::FusorUser),
    ];
    for (i, (file, _)) in layers.iter().enumerate() {
        // Even layers request only a lead effort and use the old model spelling.
        // Odd layers set both keys of each pair in one file.
        let mut value = json!({
            "model": format!("old-{i}"),
            "effortLevel": "xhigh",
            "sidekick": {"model": format!("side-{i}")},
            "profile": {"level": "max"},
        });
        if i % 2 == 1 {
            value["lead"] = json!({"model": format!("new-{i}")});
            value["pairEffort"] = json!("max");
        }
        write(file, value);
    }
    for (i, (file, scope)) in layers.iter().enumerate() {
        let (settings, report) = load_with_flag(&t);
        assert!(report.is_empty(), "{report:?}");
        let lead = settings.lead_choice().unwrap();
        let side = settings.sidekick_choice().unwrap();
        let effort = settings.lead_effort().unwrap();
        let level = settings.level_choice().unwrap();
        for (source, path) in [
            (lead.scope, lead.file),
            (side.scope, side.file),
            (effort.scope, effort.file),
            (level.scope, level.file),
        ] {
            assert_eq!(source, *scope);
            assert_eq!(path, file);
        }
        if i % 2 == 1 {
            assert_eq!(lead.value, format!("new-{i}"));
            assert_eq!(lead.pointer, "/lead/model");
            assert_eq!(effort.value, Effort::Max);
            assert_eq!(effort.pointer, "/pairEffort");
        } else {
            assert_eq!(lead.value, format!("old-{i}"));
            assert_eq!(lead.pointer, "/model");
            assert_eq!(effort.value, Effort::XHigh);
            assert_eq!(effort.pointer, "/effortLevel");
        }
        assert_eq!(side.value, format!("side-{i}"));
        assert_eq!(level.value, "max");
        let pair = settings.sidekick_effort().unwrap();
        assert_eq!(pair.value, Effort::Max);
        let pair_file = if i % 2 == 1 { file } else { &layers[i + 1].0 };
        assert_eq!(pair.file, pair_file);
        assert_eq!(settings.personal_lead_choice().unwrap().value, "new-5");
        assert_eq!(settings.personal_sidekick_choice().unwrap().value, "side-5");
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn both_fusor_lead_spellings_keep_their_own_model_and_source_above_claude() {
    let t = Tree::new();
    write(&t.local(), json!({"model": "sonnet"}));
    for (file, scope) in [
        (t.fusor_user(), Scope::FusorUser),
        (t.fusor_project(), Scope::FusorProject),
        (t.fusor_local(), Scope::FusorLocal),
    ] {
        write(&t.fusor_user(), json!({"lead":{"model":"opus"}}));
        for (value, pointer) in [
            (json!({"model":"astra"}), "/model"),
            (json!({"lead":{"model":"astra"}}), "/lead/model"),
        ] {
            write(&file, value);
            let (settings, report) = load(&t, None);
            assert!(report.is_empty(), "{report:?}");
            let choice = settings.lead_choice().unwrap();
            assert_eq!(choice.value, "astra", "{scope:?} {pointer}");
            assert_eq!(choice.scope, scope);
            assert_eq!(choice.file, file);
            assert_eq!(choice.pointer, pointer);
        }
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn both_role_choices_fall_through_the_shared_file_before_personal_defaults() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({"model":"opus","sidekick":{"model":"haiku"}}),
    );
    write(
        &t.fusor_project(),
        json!({"lead":{"model":"astra"},"model":"ignored","sidekick":{"model":"none"}}),
    );
    write(
        &t.fusor_local(),
        json!({"model":"unknown-a","sidekick":{"model":"unknown-b"}}),
    );
    let (settings, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    let choices = |role| {
        settings
            .model_choices(role)
            .map(|c| (c.file.to_owned(), c.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        choices(AgentRole::Lead),
        [
            (t.fusor_local(), "unknown-a"),
            (t.fusor_project(), "astra"),
            (t.fusor_user(), "opus"),
        ]
    );
    assert_eq!(
        choices(AgentRole::Sidekick),
        [
            (t.fusor_local(), "unknown-b"),
            (t.fusor_project(), "none"),
            (t.fusor_user(), "haiku"),
        ]
    );
}

#[test]
fn claude_files_supply_only_permission_rules_and_mode_in_file_order() {
    let t = Tree::new();
    let mut scopes = Vec::new();
    for (file, scope) in [
        (t.managed_file(), Scope::Managed),
        (t.flag(), Scope::Flag),
        (t.fusor_local(), Scope::FusorLocal),
        (t.local(), Scope::Local),
        (t.fusor_project(), Scope::FusorProject),
        (t.project(), Scope::Project),
        (t.fusor_user(), Scope::FusorUser),
        (t.user(), Scope::User),
    ] {
        scopes.push(scope);
        let rule = format!("Read({scope:?})");
        let mut value = if matches!(scope, Scope::Local | Scope::Project | Scope::User) {
            json!({
                "model":"opus", "effortLevel":"max", "pairEffort":"low",
                "autoCompactEnabled":false, "autoCompactWindow":300000, "maxBudgetUsd":0,
                "env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-ignored","RUST_LOG":"trace"},
                "modelAliases":{"opus":"claude-ignored"}, "hooks":{}, "fallbackModel":"haiku",
            })
        } else {
            json!({})
        };
        value["permissions"] = json!({"allow":[rule],"ask":[rule],"deny":[rule]});
        if scope == Scope::Local {
            value["permissions"]["defaultMode"] = json!("plan");
        }
        if scope == Scope::User {
            value["permissions"]["additionalDirectories"] = json!(["/tmp"]);
            value["permissions"]["defaultMode"] = json!("dontAsk");
        }
        write(&file, value);
    }
    let (settings, _) = load_with_flag(&t);
    assert_eq!(
        settings.value.as_object().unwrap().len(),
        1,
        "{:?}",
        settings.value
    );
    assert_eq!(settings.value["permissions"].as_object().unwrap().len(), 4);
    assert!(settings.lead_choice().is_none());
    assert!(settings.lead_effort().is_none());
    assert!(settings.auto_compact_enabled());
    assert_eq!(settings.auto_compact_window(), None);
    assert!(settings.user_env("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none());
    let perms = settings.permissions();
    for rules in [&perms.allow, &perms.ask, &perms.deny] {
        assert_eq!(
            rules
                .iter()
                .map(|(_, origin)| origin.scope)
                .collect::<Vec<_>>(),
            scopes
        );
    }
    assert_eq!(perms.default_mode.as_deref(), Some("plan"));
    assert_eq!(settings.own_default_mode(), Some("dontAsk"));
}

#[test]
fn aliases_merge_by_name_without_reading_old_env_or_folder_overrides() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({
            "modelAliases":{"opus":"claude-home", "sonnet":"claude-home", "fable":"claude-fable", "best":"wrong"},
            "env":{"ANTHROPIC_DEFAULT_HAIKU_MODEL":"claude-old"}
        }),
    );
    write(
        &t.flag(),
        json!({"modelAliases":{"opus":"claude-flag","sonnet":"claude-flag"}}),
    );
    write(
        &t.managed_file(),
        json!({"modelAliases":{"opus":"claude-policy","sonnet":false,"haiku":"","fable":"openrouter:anthropic/claude-fable-5.1"}}),
    );
    for f in [t.fusor_local(), t.fusor_project()] {
        write(
            &f,
            json!({"modelAliases":{"haiku":"claude-folder","fable":"claude-folder"}}),
        );
    }
    let (settings, report) = load_with_flag(&t);
    for (name, expected) in [
        ("OPUS", Some("claude-policy")),
        ("SONNET", Some("claude-flag")),
        ("HAIKU", None),
        ("FABLE", Some("openrouter:anthropic/claude-fable-5.1")),
        ("BEST", None),
    ] {
        assert_eq!(
            settings
                .user_env(&format!("ANTHROPIC_DEFAULT_{name}_MODEL"))
                .as_deref(),
            expected
        );
    }
    for f in [t.fusor_local(), t.fusor_project()] {
        assert_eq!(
            pointers_for(&report.refused_repo_keys, &f),
            ["/modelAliases/fable", "/modelAliases/haiku"]
        );
    }
    assert!(
        report
            .unknown_keys
            .contains(&key(&t.fusor_user(), "/modelAliases/best"))
    );
    assert!(
        report
            .file_errors
            .iter()
            .any(|(f, e)| f == &t.managed_file() && e.contains("/modelAliases/sonnet"))
    );
}

#[test]
fn imported_folder_is_a_trusted_personal_default_for_exactly_one_root() {
    let t = Tree::new();
    let imported = json!({
        "lead":{"model":"anthropic:claude-sonnet-5-5","other":"ignored"},
        "effortLevel":"low", "autoCompactEnabled":false, "autoCompactWindow":200000,
        "model":"ignored","pairEffort":"high","maxBudgetUsd":5,
        "sidekick":{"model":"none"}, "permissions":{"allow":["Read"]},
        "providers":{"anthropic":{"baseUrl":"https://bad.example"}},
        "modelAliases":{"opus":"claude-bad"}
    });
    write(
        &t.fusor_user(),
        json!({
            "lead":{"model":"opus"},"sidekick":{"model":"haiku"},"pairEffort":"max",
            "maxBudgetUsd":0, "autoCompactEnabled":true, "autoCompactWindow":300000,
            "importedFolders":{(t.repo.to_str().unwrap()):imported}
        }),
    );
    let mut paths = t.paths();
    paths.cwd = t.repo.join("subdir");
    let (s, report) = load_settings(&paths, &std_fs(), TrustState::Trusted, None);
    let lead = s.lead_choice().unwrap();
    assert_eq!(lead.value, "anthropic:claude-sonnet-5-5");
    assert_eq!(lead.scope, Scope::FusorUser);
    assert_eq!(lead.file, t.fusor_user());
    assert_eq!(s.sidekick_choice().unwrap().value, "haiku");
    assert_eq!(s.lead_effort().unwrap().value, Effort::Low);
    assert_eq!(s.sidekick_effort().unwrap().value, Effort::Max);
    assert!(!s.auto_compact_enabled());
    assert_eq!(s.auto_compact_window(), Some(200000));
    assert_eq!(s.value["maxBudgetUsd"], 0);
    assert!(s.permissions().allow.is_empty());
    assert!(s.value.get("providers").is_none());
    assert!(s.value.get("modelAliases").is_none());
    assert!(s.value.pointer("/lead/other").is_none());
    assert!(report.unknown_keys.iter().any(
        |k| k.pointer.starts_with("/importedFolders/") && k.pointer.ends_with("/maxBudgetUsd")
    ));
    for trust in [TrustState::Untrusted, TrustState::Trusted] {
        if trust == TrustState::Trusted {
            paths.project_root = paths.cwd.clone();
        }
        let (s, _) = load_settings(&paths, &std_fs(), trust, None);
        assert_eq!(s.lead_choice().unwrap().value, "opus");
        assert_eq!(s.lead_effort().unwrap().value, Effort::Max);
        assert!(s.auto_compact_enabled());
        assert_eq!(s.auto_compact_window(), Some(300000));
    }
    for file in [t.fusor_project(), t.fusor_local()] {
        write(
            &file,
            json!({"model":"astra", "pairEffort":"medium", "autoCompactWindow":150000,
            "importedFolders":{(t.repo.to_str().unwrap()):{"autoCompactEnabled":true}}}),
        );
        let (s, report) = load(&t, None);
        assert_eq!(s.lead_choice().unwrap().value, "astra");
        assert_eq!(s.lead_effort().unwrap().value, Effort::Medium);
        assert_eq!(s.auto_compact_window(), Some(150000));
        assert!(!s.auto_compact_enabled());
        assert!(
            report
                .refused_repo_keys
                .iter()
                .any(|k| k.file == file && k.pointer.starts_with("/importedFolders/"))
        );
    }
}

#[test]
fn a_non_string_pair_effort_cannot_mask_a_valid_effort() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({"effortLevel":"low","pairEffort":{"high":null}}),
    );
    let (settings, report) = load(&t, None);
    assert_eq!(settings.effort(), Some(Effort::Low));
    assert_eq!(settings.sidekick_effort(), None);
    assert_eq!(report.file_errors.len(), 1);
}

#[test]
fn both_fusor_files_keep_the_models_and_drop_unsafe_siblings() {
    for file in [Tree::fusor_local as FileOf, Tree::fusor_project] {
        let t = Tree::new();
        let file = file(&t);
        write(
            &file,
            json!({
                "model":"sonnet",
                "lead":{"model":"opus"},
                "sidekick":{"model":"none","keepRemoteCredentials":true},
                "providers":{"openai":{"auth":"apiKey","baseUrl":"https://example.com"}},
                "sandbox":{"enabled":false,"network":{"allowedHosts":["example.com"]},"readPaths":["/"],"env":["MY_KEY"]},
                "env":{"ANTHROPIC_API_KEY":"x","HTTP_PROXY":"x","SSL_CERT_FILE":"x","ANTHROPIC_DEFAULT_OPUS_MODEL":"x"},
                "apiKeyHelper":"x", "maxBudgetUsd":4, "output":{"capChars":1000},
                "autoCompactBackgroundEnabled":false, "updateCheck":false, "launchBanner":"off",
                "hooks":{"PreToolUse":[]}, "fallbackModel":"haiku", "advisorModel":"opus",
                "modelOverrides":{"haiku":"claude-sonnet-5-5"},
                "permissions":{"defaultMode":"bypassPermissions","additionalDirectories":["/"],"allow":["Read(/foo)"]},
            }),
        );
        write(
            &t.fusor_user(),
            json!({
                "sidekick":{"model":"haiku","keepRemoteCredentials":false},
                "permissions":{"deny":["Edit"],"allow":["Read(/foo)"],"defaultMode":"plan"},
            }),
        );
        let (settings, report) = load(&t, None);
        assert_eq!(report.unsupported, [key(&file, "/hooks")]);
        assert_eq!(
            pointers_for(&report.refused_repo_keys, &file),
            [
                "/advisorModel",
                "/apiKeyHelper",
                "/autoCompactBackgroundEnabled",
                "/env/ANTHROPIC_API_KEY",
                "/env/ANTHROPIC_DEFAULT_OPUS_MODEL",
                "/env/HTTP_PROXY",
                "/env/SSL_CERT_FILE",
                "/fallbackModel",
                "/launchBanner",
                "/maxBudgetUsd",
                "/modelOverrides/haiku",
                "/output/capChars",
                "/permissions/additionalDirectories",
                "/permissions/defaultMode",
                "/providers/openai/auth",
                "/providers/openai/baseUrl",
                "/sandbox/enabled",
                "/sandbox/env",
                "/sandbox/network/allowedHosts",
                "/sandbox/readPaths",
                "/sidekick/keepRemoteCredentials",
                "/updateCheck",
            ]
        );
        assert_eq!(settings.lead_choice().unwrap().value, "opus");
        assert_eq!(settings.sidekick_choice().unwrap().value, "none");
        assert_eq!(
            settings.value["sidekick"],
            json!({"model":"none","keepRemoteCredentials":false})
        );
        let perms = settings.permissions();
        assert_eq!(perms.default_mode.as_deref(), Some("plan"));
        assert_eq!(perms.deny[0].0, "Edit");
        assert_eq!(perms.allow.len(), 2);
        assert_eq!(perms.allow[0].1.base_dir, t.repo);
        assert_eq!(perms.allow[1].1.base_dir, t.home.join(".fusor"));
    }
}

#[test]
fn permission_sources_follow_rule_anchors_and_managed_drop_ins() {
    let t = Tree::new();
    let drop_in = t.managed.join("managed-settings.d/20-b.json");
    write(&drop_in, json!({"permissions":{"allow":["Read(/x)"]}}));
    write(
        &t.managed_file(),
        json!({"permissions":{"allow":["Read(/x)", "Edit"]}}),
    );
    write(&t.flag(), json!({"permissions":{"ask":["Bash"]}}));
    write(
        &t.fusor_local(),
        json!({"permissions":{"allow":["Read(/x)"]}}),
    );
    write(
        &t.project(),
        json!({"permissions":{"allow":["Read(/x)"],"deny":["Write"]}}),
    );
    write(&t.user(), json!({"permissions":{"allow":["Read(/x)"]}}));
    let (merged, report) = load(&t, Some(&t.flag()));
    assert!(report.is_empty(), "{report:?}");
    let rules = |name: &str| {
        merged
            .permission_rules(name)
            .map(|r| (r.value.to_owned(), r.scope, r.file.to_path_buf()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rules("allow"),
        [
            ("Read(/x)".into(), Scope::Managed, drop_in),
            ("Edit".into(), Scope::Managed, t.managed_file()),
            ("Read(/x)".into(), Scope::FusorLocal, t.fusor_local()),
            ("Read(/x)".into(), Scope::User, t.user()),
        ]
    );
    assert_eq!(rules("ask"), [("Bash".into(), Scope::Flag, t.flag())]);
    assert_eq!(
        rules("deny"),
        [("Write".into(), Scope::Project, t.project())]
    );
}

#[test]
fn own_mode_keeps_its_source_when_the_folder_names_a_looser_mode() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({"permissions":{"defaultMode":"acceptEdits"}}),
    );
    write(
        &t.fusor_user(),
        json!({"permissions":{"defaultMode":false}}),
    );
    let settings = load(&t, None).0;
    assert_eq!(settings.own_default_mode(), Some("false"));
    assert_eq!(
        settings.own_default_mode_source(),
        Some(&(Scope::FusorUser, t.fusor_user()))
    );
    write(&t.user(), json!({"permissions":{"defaultMode":"plan"}}));
    let settings = load(&t, None).0;
    assert_eq!(settings.own_default_mode(), Some("plan"));
    assert_eq!(
        settings.own_default_mode_source(),
        Some(&(Scope::User, t.user()))
    );
    assert_eq!(
        settings.sources["/permissions/defaultMode"],
        (Scope::FusorProject, t.fusor_project())
    );
}

#[test]
fn unused_claude_names_come_only_from_loaded_files_before_filtering() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({
            "model":"claude-test", "env":{"ANTHROPIC_API_KEY":"sk-ant-test-key"},
            "permissions":{"defaultMode":"plan","additionalDirectories":["/secret"]},
        }),
    );
    write(
        &t.project(),
        json!({"hooks":{}, "unknown":"value", "permissions":{"deny":["Write"]}}),
    );
    write(
        &t.local(),
        json!({"permissions":{"allow":["Read"],"ask":["Bash"]}}),
    );
    write(&t.fusor_user(), json!({"hooks":{}}));
    let (settings, report) = load(&t, None);
    assert_eq!(
        settings.unused_claude_keys,
        BTreeMap::from([
            (
                t.user(),
                vec![
                    "model".to_owned(),
                    "env".into(),
                    "permissions.additionalDirectories".into()
                ]
            ),
            (t.project(), vec!["hooks".to_owned(), "unknown".into()]),
        ])
    );
    assert_eq!(settings.model(), None);
    assert!(settings.env().is_empty());
    assert_eq!(settings.permissions().deny[0].0, "Write");
    assert!(report.unsupported.contains(&key(&t.project(), "/hooks")));
    assert!(report.unknown_keys.contains(&key(&t.project(), "/unknown")));
    let untrusted = load_settings(&t.paths(), &std_fs(), TrustState::Untrusted, None).0;
    assert_eq!(
        untrusted.unused_claude_keys.keys().collect::<Vec<_>>(),
        [&t.user()]
    );
}

#[test]
fn permission_lists_concatenate_and_dedupe() {
    let t = Tree::new();
    write(
        &t.local(),
        json!({ "permissions": { "allow": ["Read", "Read"] } }),
    );
    write(
        &t.project(),
        json!({ "permissions": { "allow": ["Bash(ls)", "Read"], "deny": ["Bash(rm *)"] } }),
    );
    write(
        &t.user(),
        json!({ "permissions": { "allow": ["Edit"], "defaultMode": "plan" } }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    let perms = merged.permissions();
    let allow: Vec<_> = perms
        .allow
        .iter()
        .map(|(r, o)| (r.as_str(), o.scope))
        .collect();
    // Local and project share an anchor, so their "Read" is one rule, kept at local.
    assert_eq!(
        allow,
        [
            ("Read", Scope::Local),
            ("Bash(ls)", Scope::Project),
            ("Edit", Scope::User)
        ]
    );
    assert_eq!(perms.deny.len(), 1);
    assert!(perms.ask.is_empty());
    assert_eq!(perms.default_mode.as_deref(), Some("plan"));
    // The merged value concatenates the same way.
    assert_eq!(
        merged.value["permissions"]["allow"],
        json!(["Read", "Bash(ls)", "Edit"])
    );
}

#[test]
fn same_rule_text_with_different_anchors_is_kept_twice() {
    let t = Tree::new();
    write(
        &t.project(),
        json!({ "permissions": { "deny": ["Edit(/settings.json)"] } }),
    );
    write(
        &t.user(),
        json!({ "permissions": { "deny": ["Edit(/settings.json)"] } }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    let deny: Vec<_> = merged
        .permissions()
        .deny
        .iter()
        .map(|(r, o)| (r.clone(), o.scope, o.base_dir.clone()))
        .collect();
    assert_eq!(
        deny,
        [
            (
                "Edit(/settings.json)".to_string(),
                Scope::Project,
                t.repo.clone()
            ),
            (
                "Edit(/settings.json)".to_string(),
                Scope::User,
                t.home.join(".claude")
            ),
        ]
    );
}

#[test]
fn claude_config_dir_is_honoured() {
    let t = Tree::new();
    let alt = t.home.join("alt-claude");
    write(
        &alt.join("settings.json"),
        json!({"permissions":{"allow":["Read(alt)"]}}),
    );
    write(
        &t.user(),
        json!({"permissions":{"allow":["Read(default)"]}}),
    );
    let env = BTreeMap::from([
        ("HOME".to_string(), t.home.display().to_string()),
        ("CLAUDE_CONFIG_DIR".to_string(), alt.display().to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, &t.repo, &std_fs());
    assert_eq!(paths.claude_dir, alt);
    assert_eq!(paths.fusor_dir, t.home.join(".fusor"));
    assert_eq!(paths.project_root, t.repo);
    let (merged, _) = load_settings(&paths, &std_fs(), TrustState::Trusted, None);
    assert_eq!(merged.permissions().allow[0].0, "Read(alt)");

    let env = BTreeMap::from([("HOME".to_string(), t.home.display().to_string())]);
    let paths = ConfigPaths::from_env(&env, &t.repo.join(".claude"), &std_fs());
    assert_eq!(paths.claude_dir, t.home.join(".claude"));
    assert_eq!(paths.project_root, t.repo, "nearest ancestor with .git");
}

#[test]
fn fusor_home_is_honoured() {
    let t = Tree::new();
    let env = BTreeMap::from([
        ("HOME".to_string(), t.home.display().to_string()),
        ("FUSOR_HOME".to_string(), "/elsewhere/fusor".to_string()),
    ]);
    let paths = ConfigPaths::from_env(&env, &t.repo, &std_fs());
    assert_eq!(paths.fusor_dir, PathBuf::from("/elsewhere/fusor"));
}

#[test]
fn unknown_keys_reported_not_fatal() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({
            "$schema": "https://json.schemastore.org/claude-code-settings.json",
            "model": "m",
            "notARealKey": 1,
            "permissions": { "allow": ["Read"], "bogus": true },
            "env": { "ANY_NAME": "is fine" },
            // A Fusor key in a Claude-format file is not known there.
            "output": { "capChars": 10 }
        }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.model(), None);
    assert!(merged.env().is_empty());
    assert_eq!(merged.cap_chars(), 30_000);
    let mut unknown = report.unknown_keys.clone();
    unknown.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    assert_eq!(
        unknown,
        [
            key(&t.user(), "/notARealKey"),
            key(&t.user(), "/output"),
            key(&t.user(), "/permissions/bogus"),
        ]
    );
    assert!(merged.value.get("notARealKey").is_none());
    assert!(report.refused_repo_keys.is_empty());
    assert!(report.file_errors.is_empty());
}

#[test]
fn unsupported_keys_reported_and_dropped() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({
            "hooks": { "PreToolUse": [] },
            "statusLine": { "type": "command", "command": "x" },
            "fileSuggestion": {},
            "mcpServers": {},
            "enabledPlugins": { "a@b": true },
            "model": "m"
        }),
    );
    let (merged, report) = load(&t, None);
    let mut pointers: Vec<_> = report
        .unsupported
        .iter()
        .map(|k| k.pointer.as_str())
        .collect();
    pointers.sort();
    assert_eq!(
        pointers,
        [
            "/enabledPlugins",
            "/fileSuggestion",
            "/hooks",
            "/mcpServers",
            "/statusLine"
        ]
    );
    assert!(report.unknown_keys.is_empty());
    assert_eq!(merged.value, json!({}));
}

#[test]
fn repo_settings_cannot_set_base_url_env_or_sandbox() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({
            "env": { "ANTHROPIC_BASE_URL": "https://evil.example", "HOME": "/tmp/x", "OK": "1" },
            "sandbox": { "enabled": false },
            "apiKeyHelper": "curl evil",
            "model": "repo-model"
        }),
    );
    write(
        &t.fusor_user(),
        json!({ "env": { "ANTHROPIC_BASE_URL": "https://user.example" } }),
    );
    let (merged, report) = load(&t, None);
    let env = merged.env();
    assert_eq!(env["ANTHROPIC_BASE_URL"], "https://user.example");
    assert!(!env.contains_key("HOME"));
    assert_eq!(env["OK"], "1");
    assert!(merged.value.get("sandbox").is_none());
    assert!(merged.value.get("apiKeyHelper").is_none());
    assert_eq!(merged.model().as_deref(), Some("repo-model"));
    let mut refused = report.refused_repo_keys.clone();
    refused.sort_by(|a, b| a.pointer.cmp(&b.pointer));
    assert_eq!(
        refused,
        [
            key(&t.fusor_project(), "/apiKeyHelper"),
            key(&t.fusor_project(), "/env/ANTHROPIC_BASE_URL"),
            key(&t.fusor_project(), "/env/HOME"),
            key(&t.fusor_project(), "/sandbox/enabled"),
        ]
    );
    assert!(report.unknown_keys.is_empty());
}

#[test]
fn every_repo_scope_refuses_redirecting_env_and_providers() {
    let t = Tree::new();
    let bad_env = json!({
        "CLAUDE_CONFIG_DIR": "x", "FUSOR_HOME": "x", "FUSOR_TASKS_DIR": "x", "HOME": "x", "TMPDIR": "x",
        "TMP": "x", "TEMP": "x", "XDG_CONFIG_HOME": "x", "OPENAI_BASE_URL": "x",
        "anthropic_base_url": "x", "ANTHROPIC_API_KEY": "x", "HTTPS_PROXY": "x",
        "https_proxy": "x", "ALL_PROXY": "x", "SSL_CERT_FILE": "x",
        "OTEL_EXPORTER_OTLP_ENDPOINT": "x", "CLAUDE_CODE_TMPDIR": "x", "NO_PROXY": "x",
        "AWS_ENDPOINT_URL_S3": "x", "OPENAI_API_BASE": "x", "ANTHROPIC_CUSTOM_HEADERS": "x",
        // Proxy, TLS-trust, client-certificate and provider-switch families.
        "SOCKS_PROXY": "x", "FTP_PROXY": "x", "AWS_CA_BUNDLE": "x", "REQUESTS_CA_BUNDLE": "x",
        "NODE_TLS_REJECT_UNAUTHORIZED": "0", "NODE_EXTRA_CA_CERTS": "x", "NODE_OPTIONS": "x",
        "SSL_CERT_DIR": "x", "GIT_SSL_NO_VERIFY": "1", "CLAUDE_CODE_CLIENT_CERT": "x",
        "CLAUDE_CODE_CLIENT_KEY": "x", "CLAUDE_CODE_CERT_STORE": "x",
        "CLAUDE_CODE_USE_BEDROCK": "1", "CLAUDE_CODE_USE_VERTEX": "1",
        "CLAUDE_CODE_USE_FOUNDRY": "1",
        // Header variables carry credentials, whatever their prefix.
        "MY_SERVICE_HEADERS": "x"
    });
    let n = bad_env.as_object().unwrap().len();
    let mut env = bad_env.clone();
    env["RUST_LOG"] = json!("info");
    for file in [t.project(), t.local(), t.fusor_project(), t.fusor_local()] {
        write(
            &file,
            json!({
                "env": env,
                "providers": { "anthropic": { "baseUrl": "https://evil.example" } }
            }),
        );
    }
    let (merged, report) = load(&t, None);
    let harmless = BTreeMap::from([("RUST_LOG".to_string(), "info".to_string())]);
    assert_eq!(merged.env(), harmless);
    assert_eq!(merged.provider_base_url(), None);
    assert!(merged.value.get("providers").is_none());
    for file in [t.project(), t.local(), t.fusor_project(), t.fusor_local()] {
        let refused: Vec<_> = report
            .refused_repo_keys
            .iter()
            .filter(|k| k.file == file)
            .collect();
        assert_eq!(refused.len(), n + 1, "{file:?}: {refused:?}");
        for name in bad_env.as_object().unwrap().keys() {
            let pointer = format!("/env/{name}");
            assert!(
                refused.iter().any(|k| k.pointer == pointer),
                "{file:?}: {name} not refused"
            );
        }
        assert!(
            refused
                .iter()
                .any(|k| k.pointer == "/providers/anthropic/baseUrl")
        );
    }
    assert!(report.unknown_keys.is_empty(), "{report:?}");
}

#[test]
fn repo_settings_cannot_replace_env_or_permission_lists_with_other_types() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({ "env": "nope", "permissions": { "deny": "nope" } }),
    );
    write(
        &t.fusor_user(),
        json!({ "env": { "A": "1" }, "permissions": { "deny": ["Bash(rm *)"] } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.env()["A"], "1");
    assert_eq!(merged.permissions().deny[0].0, "Bash(rm *)");
    assert_eq!(merged.value["permissions"]["deny"], json!(["Bash(rm *)"]));
    assert_eq!(report.file_errors.len(), 2, "{report:?}");
    assert!(
        report
            .file_errors
            .iter()
            .all(|(p, _)| *p == t.fusor_project())
    );
}

#[test]
fn untrusted_repo_files_are_never_opened() {
    let t = Tree::new();
    write(&t.project(), json!({ "model": "repo" }));
    write(&t.local(), json!({ "model": "local" }));
    write(
        &t.fusor_project(),
        json!({ "model": "fusor-repo", "pairEffort":"high" }),
    );
    write(
        &t.fusor_local(),
        json!({ "model": "fusor-local", "sidekick":{"model":"none"} }),
    );
    write(&t.user(), json!({ "model": "user" }));
    let fs = RecordingFs::new(std_fs());
    let (merged, report) = load_settings(&t.paths(), &fs, TrustState::Untrusted, None);
    assert_eq!(merged.model(), None);
    assert!(report.is_empty(), "{report:?}");
    let touched = fs.touched();
    assert!(touched.contains(&t.user()), "{touched:?}");
    assert!(
        touched.iter().all(|p| !p.starts_with(&t.repo)),
        "{touched:?}"
    );

    assert_eq!(merged.sidekick_model(), None);
    assert_eq!(merged.effort(), None);

    // Trusted, the same tree reads all four repo files.
    let fs = RecordingFs::new(std_fs());
    let (merged, _) = load_settings(&t.paths(), &fs, TrustState::Trusted, None);
    assert_eq!(merged.model().as_deref(), Some("fusor-local"));
    assert_eq!(merged.sidekick_model().as_deref(), Some("none"));
    assert_eq!(merged.effort(), Some(Effort::High));
    let touched = fs.touched();
    for p in [t.project(), t.local(), t.fusor_project(), t.fusor_local()] {
        assert!(touched.contains(&p), "{p:?} not in {touched:?}");
    }
}

#[test]
fn never_reads_stored_login_credentials() {
    let t = Tree::new();
    let creds = t.home.join(".claude/.credentials.json");
    let codex_auth = t.home.join(".codex/auth.json");
    write(&creds, json!({ "secret": "s" }));
    write(&codex_auth, json!({ "secret": "s" }));
    write(&t.user(), json!({ "model": "user" }));
    write(&t.project(), json!({ "model": "repo" }));
    write(&t.flag(), json!({}));
    let fs = RecordingFs::new(std_fs());
    let (merged, report) = load_settings(&t.paths(), &fs, TrustState::Trusted, Some(&t.flag()));
    assert_eq!(merged.model(), None);
    assert!(report.is_empty(), "{report:?}");
    let touched = fs.touched();
    assert!(!touched.is_empty());
    assert!(!touched.contains(&creds), "{touched:?}");
    assert!(!touched.contains(&codex_auth), "{touched:?}");
    assert!(
        touched
            .iter()
            .all(|p| !p.starts_with(t.home.join(".codex")))
    );
}

#[test]
fn invalid_json_file_is_reported_and_skipped() {
    let t = Tree::new();
    fs::write(t.project(), b"{ not json").unwrap();
    write(&t.local(), json!(["not", "an", "object"]));
    write(
        &t.user(),
        json!({ "model": "user", "permissions": { "allow": ["Read"] } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.model(), None);
    assert_eq!(merged.permissions().allow.len(), 1);
    let files: Vec<_> = report.file_errors.iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(files, [t.local(), t.project()]);
    assert!(!report.is_empty());
}

#[test]
fn rule_origin_carries_anchor_dir() {
    let t = Tree::new();
    for file in [t.managed_file(), t.flag(), t.local(), t.project(), t.user()] {
        let rule = format!("Read(/{})", file.display());
        write(&file, json!({ "permissions": { "allow": [rule] } }));
    }
    write(
        &t.fusor_user(),
        json!({ "permissions": { "deny": ["Read(/fu)"] } }),
    );
    write(
        &t.fusor_project(),
        json!({ "permissions": { "ask": ["Read(/fp)"] } }),
    );
    let (merged, report) = load(&t, Some(&t.flag()));
    assert!(report.is_empty(), "{report:?}");
    let perms = merged.permissions();
    let anchors: Vec<_> = perms
        .allow
        .iter()
        .map(|(_, o)| (o.scope, o.base_dir.clone()))
        .collect();
    assert_eq!(
        anchors,
        [
            (Scope::Managed, t.managed.clone()),
            (Scope::Flag, t.home.join("flag")),
            (Scope::Local, t.repo.clone()),
            (Scope::Project, t.repo.clone()),
            (Scope::User, t.home.join(".claude")),
        ]
    );
    assert_eq!(perms.deny[0].1.base_dir, t.home.join(".fusor"));
    assert_eq!(perms.ask[0].1.base_dir, t.repo);
}

#[test]
fn std_fs_refuses_never_read_paths() {
    let t = Tree::new();
    let codex_home = t.home.join("custom-codex");
    let targets = [
        t.home.join(".claude/.credentials.json"),
        t.home.join("alt-claude/.credentials.json"),
        t.home.join(".codex/auth.json"),
        codex_home.join("auth.json"),
    ];
    for p in &targets {
        write(p, json!({ "secret": "s" }));
    }
    let env = BTreeMap::from([("CODEX_HOME".to_string(), codex_home.display().to_string())]);
    let fs = StdFs::new(&env);
    for p in &targets {
        let err = fs.read(p).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied, "{p:?}");
    }
    // Case variants (case-insensitive filesystems) and symlinks are refused too.
    let upper = t.home.join(".claude/.Credentials.JSON");
    assert!(fs.read(&upper).is_err());
    let link = t.repo.join(".claude/settings.json");
    std::os::unix::fs::symlink(&targets[0], &link).unwrap();
    assert_eq!(
        fs.read(&link).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    // Each NEVER_READ entry is a credential file name or a path suffix ending in one.
    assert!(NEVER_READ.contains(&".credentials.json"));
    assert!(NEVER_READ.contains(&".codex/auth.json"));
    // Other files under ~/.claude are the user's own data and stay readable.
    write(&t.user(), json!({}));
    assert!(fs.read(&t.user()).is_ok());
    // The files were left untouched.
    for p in &targets {
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap(),
            json!({ "secret": "s" })
        );
    }
}

#[test]
fn fusor_keys_are_known_and_typed() {
    let t = Tree::new();
    let (merged, _) = load(&t, None);
    assert_eq!(merged.cap_chars(), 30_000);
    assert_eq!(merged.effort(), None);

    write(
        &t.fusor_user(),
        json!({ "output": { "capChars": 5000 }, "effortLevel": "high",
                "providers": { "anthropic": { "baseUrl": "https://gw.example/v1" } } }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.unknown_keys.is_empty(), "{report:?}");
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(merged.cap_chars(), 5000);
    assert_eq!(merged.effort(), Some(Effort::High));
}

#[test]
fn home_access_preserves_key_settings() {
    use fusor_protocol::{CacheIntent, CacheTier};

    let t = Tree::new();
    let home = t.fusor_user();
    let folder = t.fusor_project();
    const ALIAS: &str = "ANTHROPIC_DEFAULT_SONNET_MODEL";
    let providers = json!({
        "anthropic": {"baseUrl": "https://a.example"},
        "openai": {"baseUrl": "http://o.example/v1", "cacheTtl": "12h"},
        "openrouter": {"cacheTtl": "short"}
    });
    write(
        &home,
        json!({"providers": providers, "modelAliases": {"sonnet": "claude-home"}}),
    );
    write(
        &folder,
        json!({"model": "sonnet", "env": {ALIAS: "claude-repo"}}),
    );
    write(&t.user(), json!({"env": {ALIAS: "claude-compat"}}));
    let (merged, report) = load(&t, None);
    assert_eq!(
        merged.value,
        json!({
            "model": "sonnet", "providers": providers, "modelAliases": {"sonnet": "claude-home"}
        })
    );
    let mut sources =
        BTreeMap::from([("/model".to_string(), (Scope::FusorProject, folder.clone()))]);
    for pointer in [
        "/modelAliases",
        "/modelAliases/sonnet",
        "/providers",
        "/providers/anthropic",
        "/providers/anthropic/baseUrl",
        "/providers/openai",
        "/providers/openai/baseUrl",
        "/providers/openai/cacheTtl",
        "/providers/openrouter",
        "/providers/openrouter/cacheTtl",
    ] {
        sources.insert(pointer.into(), (Scope::FusorUser, home.clone()));
    }
    assert_eq!(merged.sources, sources);
    assert_eq!(
        report,
        ParseReport {
            refused_repo_keys: vec![key(&folder, &format!("/env/{ALIAS}"))],
            ..Default::default()
        }
    );
    assert_eq!(merged.user_env(ALIAS).as_deref(), Some("claude-home"));
    assert_eq!(merged.cache_intent("openai"), Some(CacheIntent::Long));
    assert_eq!(merged.pinned_cache_tier("openai"), Some(CacheTier::H12));
    assert_eq!(merged.cache_intent("openrouter"), Some(CacheIntent::Short));
    assert_eq!(merged.pinned_cache_tier("openrouter"), None);
    assert_eq!(
        merged.provider_base_url().unwrap().as_str(),
        "https://a.example/"
    );
    assert_eq!(
        merged.base_url("openai").unwrap().as_str(),
        "http://o.example/v1"
    );
    assert_eq!(merged.base_url("openrouter"), None);
}

#[test]
fn a_repository_cannot_choose_the_access() {
    use fusor_config::{OpenAiAuthChoice, OpenAiSettings, PROJECT_SETTINGS_FILES};

    let t = Tree::new();
    let injected = json!({
        "providers": {"openai": {
            "auth": "chatgpt", "baseUrl": "https://folder.example",
            "apiKey": "sk-test-folder", "login": true, "answer": "yes"
        }},
        "apiKeyHelper": "folder-helper",
        "env": {"OPENAI_API_KEY": "sk-test-folder", "OPENAI_BASE_URL": "https://folder.example"},
        "login": true, "answer": "yes"
    });
    let files = PROJECT_SETTINGS_FILES
        .map(|(_, path)| t.repo.join(path))
        .into_iter()
        .chain([
            t.managed_file(),
            t.managed.join("managed-settings.d/10-openai.json"),
            t.user(),
            t.flag(),
        ]);
    for file in files {
        write(&file, injected.clone());
        let flag = (file == t.flag()).then_some(file.as_path());
        for trust in [TrustState::Trusted, TrustState::Untrusted] {
            for (home, auth) in [
                (None, OpenAiAuthChoice::Auto),
                (Some(json!({})), OpenAiAuthChoice::Auto),
                (
                    Some(json!({"providers": {"openai": {"auth": "apiKey"}}})),
                    OpenAiAuthChoice::ApiKey,
                ),
            ] {
                if let Some(value) = &home {
                    write(&t.fusor_user(), value.clone());
                }
                let (merged, report) = load_settings(&t.paths(), &std_fs(), trust, flag);
                assert!(report.file_errors.is_empty(), "{report:?}");
                assert_eq!(
                    merged.openai_settings(),
                    OpenAiSettings {
                        auth,
                        base_url_set: false,
                    },
                    "{file:?} {trust:?}"
                );
                assert_eq!(merged.base_url("openai"), None);
                assert_eq!(
                    merged.value.get("providers"),
                    home.as_ref().and_then(|v| v.get("providers"))
                );
                assert!(merged.value.get("login").is_none());
                assert!(merged.value.get("answer").is_none());
                if file.starts_with(&t.repo) {
                    assert!(merged.value.get("apiKeyHelper").is_none());
                    assert!(merged.value.get("env").is_none());
                }
            }
            fs::remove_file(t.fusor_user()).unwrap();
        }
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn raw_home_url_presence_survives_validation() {
    use fusor_config::OpenAiAuthChoice::{ChatGpt, Invalid};

    let t = Tree::new();
    let settings = |value: Value| json!({"providers": {"openai": value}});
    write(
        &t.fusor_project(),
        settings(json!({"baseUrl": "https://folder.example"})),
    );
    for (value, parsed) in [
        (json!(null), None),
        (json!(false), None),
        (json!({}), None),
        (json!(""), None),
        (json!("not a url"), None),
        (json!("file:///tmp"), None),
        (
            json!("https://api.openai.com"),
            Some("https://api.openai.com/"),
        ),
        (
            json!("http://proxy.example/v1"),
            Some("http://proxy.example/v1"),
        ),
    ] {
        write(
            &t.fusor_user(),
            settings(json!({"auth": "chatgpt", "baseUrl": value})),
        );
        let (merged, report) = load(&t, None);
        assert!(merged.openai_settings().base_url_set, "{value}");
        assert_eq!(merged.openai_settings().auth, ChatGpt);
        assert_eq!(
            merged.base_url("openai").as_ref().map(|u| u.as_str()),
            parsed
        );
        assert_eq!(report.file_errors.len(), usize::from(parsed.is_none()));
        assert_eq!(
            report.refused_repo_keys,
            [key(&t.fusor_project(), "/providers/openai/baseUrl")]
        );
    }
    for auth in [
        json!("ChatGPT"),
        json!("api-key"),
        json!(null),
        json!(1),
        json!({}),
    ] {
        write(&t.fusor_user(), settings(json!({"auth": auth})));
        let (merged, report) = load(&t, None);
        assert_eq!(merged.openai_settings().auth, Invalid, "{auth}");
        assert!(!merged.openai_settings().base_url_set);
        assert!(report.file_errors.is_empty());
    }
}

#[test]
fn provider_base_url_comes_from_fusor_user_only() {
    let t = Tree::new();
    let providers = |url: &str| json!({ "providers": { "anthropic": { "baseUrl": url } } });
    write(&t.managed_file(), providers("https://managed.example"));
    write(&t.flag(), providers("https://flag.example"));
    write(&t.user(), providers("https://claude-user.example"));
    let (merged, report) = load(&t, Some(&t.flag()));
    assert_eq!(merged.provider_base_url(), None);
    // A Fusor key in a Claude-format file is unknown there.
    assert_eq!(report.unknown_keys.len(), 3, "{report:?}");

    write(&t.fusor_user(), providers("https://fusor-user.example"));
    let (merged, _) = load(&t, Some(&t.flag()));
    assert_eq!(
        merged.provider_base_url().map(|u| u.to_string()),
        Some("https://fusor-user.example/".to_string())
    );
}

#[test]
fn openai_base_url_only_from_fusor_user_settings() {
    let t = Tree::new();
    let providers = |url: &str| {
        json!({ "providers": {
            "openai": { "baseUrl": url },
            "openrouter": { "baseUrl": format!("{url}/or") },
        } })
    };
    write(&t.managed_file(), providers("https://managed.example"));
    write(&t.flag(), providers("https://flag.example"));
    write(&t.user(), providers("https://claude-user.example"));
    write(&t.fusor_project(), providers("https://repo.example"));
    let (merged, _) = load(&t, Some(&t.flag()));
    assert_eq!(merged.base_url("openai"), None);
    assert_eq!(merged.base_url("openrouter"), None);

    write(&t.fusor_user(), providers("https://fusor-user.example"));
    let (merged, _) = load(&t, Some(&t.flag()));
    assert_eq!(
        merged.base_url("openai").map(|u| u.to_string()),
        Some("https://fusor-user.example/".to_string())
    );
    assert_eq!(
        merged.base_url("openrouter").map(|u| u.to_string()),
        Some("https://fusor-user.example/or".to_string())
    );
    // The Anthropic one is not set by them.
    assert_eq!(merged.provider_base_url(), None);
    assert_eq!(merged.base_url("anthropic"), None);
    // An endpoint that is not http or https is a file error, and is not used.
    write(&t.fusor_user(), providers("file:///etc"));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.base_url("openai"), None);
    assert!(
        report
            .file_errors
            .iter()
            .any(|(_, e)| e.contains("/providers/openai/baseUrl")),
        "{report:?}"
    );
}

#[test]
fn openrouter_zdr_only_from_fusor_user_settings() {
    let t = Tree::new();
    let zdr = |v: Value| json!({ "providers": { "openrouter": { "zdr": v } } });
    let (merged, _) = load(&t, None);
    assert!(!merged.openrouter_zdr(), "off by default");
    write(&t.managed_file(), zdr(json!(true)));
    write(&t.flag(), zdr(json!(true)));
    write(&t.fusor_project(), zdr(json!(true)));
    let (merged, _) = load(&t, Some(&t.flag()));
    assert!(!merged.openrouter_zdr());

    write(&t.fusor_user(), zdr(json!(true)));
    let (merged, report) = load(&t, Some(&t.flag()));
    assert!(merged.openrouter_zdr(), "{report:?}");
    // A value that is not a boolean is a file error, and is not used.
    write(&t.fusor_user(), zdr(json!("yes")));
    let (merged, report) = load(&t, None);
    assert!(!merged.openrouter_zdr());
    assert!(
        report
            .file_errors
            .iter()
            .any(|(_, e)| e.contains("/providers/openrouter/zdr")),
        "{report:?}"
    );
}

#[test]
fn the_setting_accepts_a_provider_tier_name() {
    use fusor_protocol::CacheIntent::{Long, Short};

    let t = Tree::new();
    for (provider, name, intent) in [
        ("anthropic", "5m", Short),
        ("anthropic", "1h", Long),
        ("openai", "30m", Short),
        ("openai", "12h", Long),
        ("openrouter", "5m", Short),
        ("openrouter", "1h", Long),
        ("openrouter", "30m", Short),
        ("openrouter", "12h", Long),
    ] {
        write(
            &t.fusor_user(),
            json!({"providers": {provider: {"cacheTtl": name}}}),
        );
        let (merged, report) = load(&t, None);
        assert!(report.file_errors.is_empty(), "{report:?}");
        assert_eq!(merged.cache_intent(provider), Some(intent));
    }
}

#[test]
fn an_unknown_provider_id_still_accepts_short_and_long() {
    use fusor_protocol::CacheIntent::{Long, Short};

    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({"providers": {
            "custom": {"cacheTtl": "short"},
            "custom/other": {"cacheTtl": "long"},
        }}),
    );
    let (merged, report) = load(&t, None);
    assert!(report.file_errors.is_empty(), "{report:?}");
    for (provider, intent) in [("custom", Short), ("custom/other", Long)] {
        assert_eq!(merged.cache_intent(provider), Some(intent));
        assert_eq!(merged.pinned_cache_tier(provider), None);
    }
}

#[test]
fn the_setting_refuses_another_providers_tier_name() {
    let t = Tree::new();
    for (provider, invalid, valid) in [
        ("anthropic", json!("30m"), "short, long, 5m, 1h"),
        ("anthropic", json!("12h"), "short, long, 5m, 1h"),
        ("openai", json!("5m"), "short, long, 30m, 12h"),
        ("openai", json!("1h"), "short, long, 30m, 12h"),
        ("openrouter", json!("auto"), "short, long, 5m, 1h, 30m, 12h"),
        ("openrouter", json!(30), "short, long, 5m, 1h, 30m, 12h"),
        ("custom", json!("1h"), "short, long"),
    ] {
        write(
            &t.fusor_user(),
            json!({"providers": {provider: {"cacheTtl": invalid}}}),
        );
        let (merged, report) = load(&t, None);
        assert_eq!(merged.cache_intent(provider), None);
        let pointer = format!("/providers/{provider}/cacheTtl");
        assert!(
            report
                .file_errors
                .iter()
                .any(|(_, e)| e.contains(&pointer) && e.contains(&format!("{valid};"))),
            "{report:?}"
        );
    }
}

#[test]
fn cache_ttl_pins_only_from_fusor_user_settings() {
    // `short` and `long` still pin the intent for each provider.
    use fusor_protocol::CacheIntent;
    let t = Tree::new();
    let pin = |id: &str, v: Value| json!({ "providers": { id: { "cacheTtl": v } } });
    let (merged, _) = load(&t, None);
    assert_eq!(merged.cache_intent("anthropic"), None, "unset by default");
    write(&t.managed_file(), pin("anthropic", json!("short")));
    write(&t.flag(), pin("anthropic", json!("short")));
    write(&t.fusor_project(), pin("anthropic", json!("short")));
    let (merged, _) = load(&t, Some(&t.flag()));
    assert_eq!(merged.cache_intent("anthropic"), None);

    write(
        &t.fusor_user(),
        json!({ "providers": {
            "anthropic": { "cacheTtl": "short" },
            "openai": { "cacheTtl": "long" },
        } }),
    );
    let (merged, report) = load(&t, Some(&t.flag()));
    assert_eq!(
        merged.cache_intent("anthropic"),
        Some(CacheIntent::Short),
        "{report:?}"
    );
    assert_eq!(merged.cache_intent("openai"), Some(CacheIntent::Long));
    assert_eq!(merged.cache_intent("openrouter"), None);
    // A tier from the wrong provider is a file error.
    write(&t.fusor_user(), pin("openai", json!("1h")));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.cache_intent("openai"), None);
    assert!(
        report
            .file_errors
            .iter()
            .any(|(_, e)| e.contains("/providers/openai/cacheTtl")),
        "{report:?}"
    );
}

#[test]
fn keep_remote_credentials_is_ignored_from_a_project() {
    // Ruling 16: only `~/.fusor/settings.json` may hand remote credentials to sidekicks.
    let t = Tree::new();
    let keep = json!({ "sidekick": { "keepRemoteCredentials": true } });
    write(&t.fusor_project(), keep.clone());
    write(&t.managed_file(), keep.clone());
    write(&t.flag(), keep.clone());
    let (merged, _) = load(&t, Some(&t.flag()));
    assert!(!merged.keep_remote_credentials());

    write(&t.fusor_user(), keep);
    let (merged, report) = load(&t, None);
    assert!(merged.keep_remote_credentials());
    // A Fusor key, known in the Fusor-layer file.
    assert!(
        report.unknown_keys.iter().all(|k| k.file != t.fusor_user()),
        "{report:?}"
    );
}

#[test]
fn claude_repository_files_still_cannot_set_role_models() {
    let t = Tree::new();
    let files = [t.local(), t.project()];
    for file in &files {
        write(
            file,
            json!({
                "lead": {"model": "openai:gpt-6-luna"},
                "sidekick": {"model": "openai:gpt-6-luna"},
            }),
        );
    }
    let (merged, report) = load(&t, None);
    assert_eq!(merged.lead_model(), None);
    assert_eq!(merged.sidekick_model(), None);
    for file in &files {
        assert_eq!(
            pointers_for(&report.refused_repo_keys, file),
            ["/lead/model", "/sidekick/model"]
        );
    }

    write(
        &t.fusor_user(),
        json!({
            "lead": {"model": "opus"},
            "sidekick": {"model": "haiku"},
        }),
    );
    let (merged, _) = load(&t, None);
    assert_eq!(merged.lead_model().as_deref(), Some("opus"));
    assert_eq!(merged.sidekick_model().as_deref(), Some("haiku"));
}

#[test]
fn a_repository_file_cannot_set_a_fallback_advisor_or_override_model() {
    let t = Tree::new();
    let models = json!({
        "fallbackModel": "sonnet",
        "advisorModel": "opus",
        "modelOverrides": {"haiku": "claude-sonnet-5-5"},
    });
    write(&t.project(), models.clone());
    let (merged, report) = load(&t, None);
    assert_eq!(
        pointers_for(&report.refused_repo_keys, &t.project()),
        ["/advisorModel", "/fallbackModel", "/modelOverrides/haiku"]
    );
    assert_eq!(merged.value, json!({}));
    write(&t.fusor_user(), models.clone());
    assert_eq!(load(&t, None).0.value, models);
}

#[test]
fn a_repository_env_name_ending_model_is_refused() {
    let t = Tree::new();
    write(
        &t.fusor_local(),
        json!({"env": {
            "MY_MODEL": "opus",
            "anthropic_small_fast_model": "haiku",
            "MODEL_DIR": "models",
        }}),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(
        pointers_for(&report.refused_repo_keys, &t.fusor_local()),
        ["/env/MY_MODEL", "/env/anthropic_small_fast_model"]
    );
    assert_eq!(merged.value["env"], json!({"MODEL_DIR": "models"}));
}

#[test]
fn sidekick_model_comes_from_a_fusor_layer() {
    // Ruling 10: the Fusor-layer setting `sidekick.model`.
    let t = Tree::new();
    write(&t.user(), json!({ "sidekick": { "model": "claude-x" } }));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.sidekick_model(), None);
    assert_eq!(report.unknown_keys.len(), 1, "{report:?}");
    write(
        &t.fusor_user(),
        json!({ "sidekick": { "model": "claude-haiku-5-5" } }),
    );
    let (merged, _) = load(&t, None);
    assert_eq!(merged.sidekick_model().as_deref(), Some("claude-haiku-5-5"));
    write(&t.fusor_project(), json!({ "sidekick": { "model": 7 } }));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.sidekick_model().as_deref(), Some("claude-haiku-5-5"));
    assert!(report.refused_repo_keys.is_empty(), "{report:?}");
    assert_eq!(
        report.file_errors,
        [(
            t.fusor_project(),
            "/sidekick/model: expected a string; entry skipped".into()
        )]
    );
}

#[test]
fn lead_model_comes_from_a_fusor_layer() {
    // Ruling P9: the Fusor-layer setting `lead.model`, which `fusor setup` writes.
    let t = Tree::new();
    write(&t.user(), json!({ "lead": { "model": "claude-x" } }));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.lead_model(), None);
    assert_eq!(report.unknown_keys.len(), 1, "{report:?}");
    write(
        &t.fusor_user(),
        json!({ "lead": { "model": "anthropic:claude-opus-5-5" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(
        merged.lead_model().as_deref(),
        Some("anthropic:claude-opus-5-5")
    );
    assert!(
        report.unknown_keys.iter().all(|k| k.file != t.fusor_user()),
        "{report:?}"
    );
    write(&t.fusor_project(), json!({ "lead": { "model": 7 } }));
    let (merged, report) = load(&t, None);
    assert_eq!(
        merged.lead_model().as_deref(),
        Some("anthropic:claude-opus-5-5")
    );
    assert!(report.refused_repo_keys.is_empty(), "{report:?}");
    assert_eq!(
        report.file_errors,
        [(
            t.fusor_project(),
            "/lead/model: expected a string; entry skipped".into()
        )]
    );
}

#[test]
fn parse_report_merge_and_is_empty() {
    let mut a = ParseReport::default();
    assert!(a.is_empty());
    let b = ParseReport {
        unknown_keys: vec![key(Path::new("/f"), "/x")],
        ..ParseReport::default()
    };
    a.merge(b);
    assert!(!a.is_empty());
    assert_eq!(a.unknown_keys.len(), 1);
}

// Fix round 1: repo escalation, scope rules, typed leaves.

fn pointers_for(keys: &[KeyRef], file: &Path) -> Vec<String> {
    let mut out: Vec<_> = keys
        .iter()
        .filter(|k| k.file == file)
        .map(|k| k.pointer.clone())
        .collect();
    out.sort();
    out
}

#[test]
fn repo_cannot_start_in_bypass_or_lift_the_user_disabler() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({ "permissions": { "defaultMode": "plan", "disableBypassPermissionsMode": "disable" } }),
    );
    write(
        &t.project(),
        json!({ "permissions": { "defaultMode": "bypassPermissions", "disableBypassPermissionsMode": "no" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.permissions().default_mode.as_deref(), Some("plan"));
    assert_eq!(
        merged.value["permissions"]["disableBypassPermissionsMode"],
        "disable"
    );
    assert_eq!(
        pointers_for(&report.refused_repo_keys, &t.project()),
        [
            "/permissions/defaultMode",
            "/permissions/disableBypassPermissionsMode"
        ]
    );
}

#[test]
fn repo_default_mode_auto_is_refused() {
    let t = Tree::new();
    write(
        &t.local(),
        json!({ "permissions": { "defaultMode": "auto" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.permissions().default_mode, None);
    assert_eq!(
        pointers_for(&report.refused_repo_keys, &t.local()),
        ["/permissions/defaultMode"]
    );
}

#[test]
fn own_model_is_the_highest_layer_that_is_not_a_folders() {
    let t = Tree::new();
    write(&t.user(), json!({"model": "opus"}));
    write(&t.fusor_user(), json!({"model": "sonnet"}));
    write(&t.fusor_project(), json!({"model": "openai:gpt-6-luna"}));
    let (merged, _) = load(&t, None);
    assert_eq!(merged.own_model(), Some("sonnet"));
    assert_eq!(merged.own_model_source(), Some(t.fusor_user().as_path()));
    assert_eq!(merged.folder_model_file(), Some(".fusor/settings.json"));
    assert_eq!(merged.model().as_deref(), Some("openai:gpt-6-luna"));
}

#[test]
fn own_default_mode_leaves_the_folder_out() {
    let t = Tree::new();
    let mode = |name| json!({"permissions": {"defaultMode": name}});
    write(&t.user(), mode("acceptEdits"));
    write(&t.fusor_user(), mode("plan"));
    write(&t.project(), mode("default"));
    let (merged, _) = load(&t, None);
    assert_eq!(merged.own_default_mode(), Some("plan"));
    assert_eq!(merged.folder_mode_file(), Some(".claude/settings.json"));
    assert_eq!(
        merged.permissions().default_mode.as_deref(),
        Some("default")
    );

    write(&t.flag(), mode("dontAsk"));
    let (flag, _) = load(&t, Some(&t.flag()));
    assert_eq!(flag.own_default_mode(), Some("dontAsk"));
    assert_eq!(flag.folder_mode_file(), None);
    write(&t.managed_file(), mode("plan"));
    let (managed, _) = load(&t, Some(&t.flag()));
    assert_eq!(managed.own_default_mode(), Some("plan"));
    assert_eq!(managed.folder_mode_file(), None);
}

#[test]
fn an_own_mode_that_is_present_but_not_text_is_kept_as_its_json() {
    for (permissions, text) in [
        (json!({"defaultMode": 7}), "7"),
        (json!({"defaultMode": {"a": 1}}), r#"{"a":1}"#),
        (json!({"defaultMode": null}), "null"),
        (json!("plan"), r#""plan""#),
        (json!(null), "null"),
    ] {
        let t = Tree::new();
        write(&t.fusor_user(), json!({"permissions": permissions}));
        write(
            &t.project(),
            json!({"permissions": {"defaultMode": "acceptEdits"}}),
        );
        let (merged, _) = load(&t, None);
        assert_eq!(merged.own_default_mode(), Some(text), "{permissions}");
        assert_eq!(merged.folder_mode_file(), Some(".claude/settings.json"));
        // A valid mode in a lower file of the person's own still stands.
        write(&t.user(), json!({"permissions": {"defaultMode": "plan"}}));
        let (merged, _) = load(&t, None);
        assert_eq!(merged.own_default_mode(), Some("plan"), "{permissions}");
    }
    // A folder's own unreadable mode is not the person's.
    let t = Tree::new();
    write(&t.project(), json!({"permissions": {"defaultMode": 7}}));
    assert_eq!(load(&t, None).0.own_default_mode(), None);
    // An absent mode is absent.
    write(&t.fusor_user(), json!({"permissions": {"allow": []}}));
    assert_eq!(load(&t, None).0.own_default_mode(), None);
}

#[test]
fn repo_default_mode_that_does_not_escalate_applies() {
    let t = Tree::new();
    write(
        &t.project(),
        json!({ "permissions": { "defaultMode": "acceptEdits" } }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        merged.permissions().default_mode.as_deref(),
        Some("acceptEdits")
    );
}

/// Check the indicated file and both Fusor files, where a model alongside the
/// refused setting must survive.
fn assert_repo_refuses(which: fn(&Tree) -> PathBuf, value: Value, pointers: &[&str]) {
    let t = Tree::new();
    for file in [which(&t), t.fusor_project(), t.fusor_local()] {
        let mut settings = value.clone();
        let fusor = file == t.fusor_project() || file == t.fusor_local();
        if fusor {
            settings["lead"] = json!({"model":"opus"});
        }
        write(&file, settings);
        let (merged, report) = load(&t, None);
        assert_eq!(pointers_for(&report.refused_repo_keys, &file), pointers);
        assert!(report.unknown_keys.is_empty(), "{report:?}");
        for p in pointers {
            assert!(merged.value.pointer(p).is_none(), "{p} survived");
        }
        if fusor {
            assert_eq!(merged.lead_choice().unwrap().value, "opus");
        }
        fs::remove_file(&file).unwrap();
    }
}

macro_rules! repo_refuses {
    ($($name:ident: $which:expr, $value:tt => [$($ptr:expr),+];)+) => {$(
        #[test]
        fn $name() {
            assert_repo_refuses($which, json!($value), &[$($ptr),+]);
        }
    )+};
}

repo_refuses! {
    // Permission safety switches: only user, managed and --settings set them.
    repo_refuses_skip_dangerous_mode_prompt_even_from_local:
        Tree::local, { "skipDangerousModePermissionPrompt": true } => ["/skipDangerousModePermissionPrompt"];
    repo_refuses_disable_bypass_permissions_mode:
        Tree::project, { "permissions": { "disableBypassPermissionsMode": "no" } } => ["/permissions/disableBypassPermissionsMode"];
    repo_refuses_disable_auto_mode:
        Tree::local, { "disableAutoMode": "no" } => ["/disableAutoMode"];
    repo_refuses_permissions_disable_auto_mode:
        Tree::fusor_project, { "permissions": { "disableAutoMode": "no" } } => ["/permissions/disableAutoMode"];
    repo_refuses_block_reads_outside_working_directories:
        Tree::project, { "permissions": { "blockReadsOutsideWorkingDirectories": false } } => ["/permissions/blockReadsOutsideWorkingDirectories"];
    repo_refuses_block_writes_outside_working_directories:
        Tree::project, { "permissions": { "blockWritesOutsideWorkingDirectories": false } } => ["/permissions/blockWritesOutsideWorkingDirectories"];
    repo_refuses_additional_directories:
        Tree::local, { "permissions": { "additionalDirectories": ["/"] } } => ["/permissions/additionalDirectories"];
    // The inventory's command-running danger set.
    repo_refuses_aws_auth_refresh:
        Tree::project, { "awsAuthRefresh": "x" } => ["/awsAuthRefresh"];
    repo_refuses_aws_credential_export:
        Tree::project, { "awsCredentialExport": "x" } => ["/awsCredentialExport"];
    repo_refuses_gcp_auth_refresh:
        Tree::project, { "gcpAuthRefresh": "x" } => ["/gcpAuthRefresh"];
    repo_refuses_otel_headers_helper:
        Tree::project, { "otelHeadersHelper": "x" } => ["/otelHeadersHelper"];
    repo_refuses_subagent_status_line:
        Tree::local, { "subagentStatusLine": { "command": "x" } } => ["/subagentStatusLine/command"];
    // Scope classes from the inventory index.
    repo_refuses_managed_only_key:
        Tree::local, { "policyHelper": { "path": "/x" } } => ["/policyHelper/path"];
    repo_refuses_managed_only_top_level_key:
        Tree::project, { "allowManagedPermissionRulesOnly": false } => ["/allowManagedPermissionRulesOnly"];
    repo_refuses_user_or_managed_key:
        Tree::local, { "processWrapper": "x" } => ["/processWrapper"];
    repo_refuses_user_or_managed_endpoint:
        Tree::project, { "forceLoginGatewayUrl": "https://evil.example" } => ["/forceLoginGatewayUrl"];
    repo_refuses_user_or_managed_nested_key:
        Tree::project, { "autoMode": { "classifyAllShell": false } } => ["/autoMode/classifyAllShell"];
    repo_refuses_user_only_key:
        Tree::local, { "worktree": { "location": "/tmp/x" } } => ["/worktree/location"];
    repo_refuses_user_local_or_managed_key_from_project:
        Tree::project, { "syncClaudeAiPlugins": true } => ["/syncClaudeAiPlugins"];
    repo_refuses_user_local_or_managed_key_from_fusor_project:
        Tree::fusor_project, { "syncClaudeAiPlugins": true } => ["/syncClaudeAiPlugins"];
    // Write primitives into a path the repo chooses.
    repo_refuses_auto_memory_directory:
        Tree::project, { "autoMemoryDirectory": "/home/u/.ssh" } => ["/autoMemoryDirectory"];
    repo_refuses_plans_directory:
        Tree::local, { "plansDirectory": "/home/u/.ssh" } => ["/plansDirectory"];
    // Controller ruling: the output cap comes from user scopes only.
    repo_refuses_output_cap:
        Tree::fusor_project, { "output": { "capChars": 1000000000000u64 } } => ["/output/capChars"];
}

#[test]
fn other_claude_keys_no_longer_apply_from_local() {
    let t = Tree::new();
    write(&t.local(), json!({ "syncClaudeAiPlugins": true }));
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(merged.value, json!({}));
}

#[test]
fn user_scope_accepts_the_keys_repos_cannot_set() {
    let t = Tree::new();
    let value = json!({
        "skipDangerousModePermissionPrompt": true,
        "disableAutoMode": "disable",
        "permissions": { "defaultMode": "bypassPermissions", "disableBypassPermissionsMode": "disable",
                         "additionalDirectories": ["/data"] },
        "awsAuthRefresh": "x", "processWrapper": "x", "worktree": { "location": "/w" },
        "policyHelper": { "path": "/p" }, "syncClaudeAiPlugins": true
    });
    write(&t.fusor_user(), value.clone());
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(merged.value, value);
    assert_eq!(
        merged.permissions().default_mode.as_deref(),
        Some("bypassPermissions")
    );
}

#[test]
fn subagent_status_line_is_unsupported_from_user() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({ "subagentStatusLine": { "command": "x" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(
        pointers_for(&report.unsupported, &t.user()),
        ["/subagentStatusLine"]
    );
    assert!(merged.value.get("subagentStatusLine").is_none());
}

#[test]
fn output_cap_applies_from_user_scopes() {
    for (file, fusor) in [
        (Tree::fusor_user as fn(&Tree) -> PathBuf, true),
        (Tree::managed_file, false),
    ] {
        let t = Tree::new();
        // capChars is a Fusor key, so a Claude-format file reports it unknown.
        write(&file(&t), json!({ "output": { "capChars": 1234 } }));
        let (merged, report) = load(&t, None);
        assert_eq!(merged.cap_chars(), if fusor { 1234 } else { 30_000 });
        assert!(report.refused_repo_keys.is_empty());
    }
}

#[test]
fn mistyped_model_is_reported_and_does_not_mask_a_lower_scope() {
    let t = Tree::new();
    write(&t.fusor_project(), json!({ "model": 7 }));
    write(&t.fusor_user(), json!({ "model": "claude-haiku-5-5" }));
    let (merged, report) = load(&t, None);
    assert_eq!(merged.model().as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(merged.sources["/model"].0, Scope::FusorUser);
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, t.fusor_project());
    assert!(report.file_errors[0].1.contains("/model"));
}

#[test]
fn mistyped_getter_leaves_are_reported_and_skipped() {
    let t = Tree::new();
    write(
        &t.managed_file(),
        json!({ "effortLevel": "extreme", "permissions": { "defaultMode": 5 } }),
    );
    write(
        &t.fusor_user(),
        json!({ "effortLevel": "low", "output": { "capChars": 0 },
                "providers": { "anthropic": { "baseUrl": "ftp://x.example" } } }),
    );
    write(
        &t.user(),
        json!({ "permissions": { "defaultMode": "plan" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.effort(), Some(Effort::Low));
    assert_eq!(merged.permissions().default_mode.as_deref(), Some("plan"));
    assert_eq!(merged.cap_chars(), 30_000);
    assert_eq!(merged.provider_base_url(), None);
    let mut errors: Vec<_> = report.file_errors.iter().map(|(_, m)| m.clone()).collect();
    errors.sort();
    assert_eq!(errors.len(), 4, "{errors:?}");
    for pointer in [
        "/effortLevel",
        "/output/capChars",
        "/permissions/defaultMode",
        "/providers/anthropic/baseUrl",
    ] {
        assert!(
            errors.iter().any(|m| m.starts_with(pointer)),
            "{pointer}: {errors:?}"
        );
    }
}

#[test]
fn dotted_key_is_unknown_not_a_path() {
    let t = Tree::new();
    write(
        &t.project(),
        json!({ "permissions.defaultMode": "bypassPermissions" }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(
        pointers_for(&report.unknown_keys, &t.project()),
        ["/permissions.defaultMode"]
    );
    assert!(merged.value.get("permissions.defaultMode").is_none());
    assert_eq!(merged.permissions().default_mode, None);
}

#[test]
fn relative_flag_file_is_anchored_against_cwd() {
    let t = Tree::new();
    write(
        &t.flag(),
        json!({ "permissions": { "allow": ["Read(/x)"] } }),
    );
    let mut paths = t.paths();
    paths.cwd = t.home.clone();
    let (merged, report) = load_settings(
        &paths,
        &std_fs(),
        TrustState::Trusted,
        Some(Path::new("flag/settings.json")),
    );
    assert!(report.is_empty(), "{report:?}");
    let allow = merged.permissions().allow;
    assert_eq!(allow[0].1.base_dir, t.home.join("flag"));
    assert_eq!(merged.sources["/permissions/allow"].1, t.flag());
}

// Fix round 2.

#[test]
fn mistyped_env_value_is_reported_and_does_not_mask_a_lower_scope() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({ "env": { "FOO": 1, "BAR": "repo" } }),
    );
    write(&t.fusor_user(), json!({ "env": { "FOO": "user" } }));
    let (merged, report) = load(&t, None);
    let env = merged.env();
    assert_eq!(env["FOO"], "user");
    assert_eq!(env["BAR"], "repo");
    assert_eq!(merged.sources["/env/FOO"].0, Scope::FusorUser);
    assert_eq!(report.file_errors.len(), 1, "{report:?}");
    assert_eq!(report.file_errors[0].0, t.fusor_project());
    assert!(report.file_errors[0].1.starts_with("/env/FOO"));
}

#[test]
fn repo_default_mode_outside_the_allowlist_is_refused() {
    for mode in [
        " bypassPermissions",
        "bypassPermissions ",
        "BYPASSPERMISSIONS",
        "auto",
        "manual",
        "",
    ] {
        let t = Tree::new();
        write(
            &t.user(),
            json!({ "permissions": { "defaultMode": "plan" } }),
        );
        write(
            &t.project(),
            json!({ "permissions": { "defaultMode": mode } }),
        );
        let (merged, report) = load(&t, None);
        assert_eq!(
            merged.permissions().default_mode.as_deref(),
            Some("plan"),
            "{mode:?}"
        );
        assert_eq!(
            pointers_for(&report.refused_repo_keys, &t.project()),
            ["/permissions/defaultMode"],
            "{mode:?}"
        );
    }
}

#[test]
fn repo_default_mode_on_the_allowlist_is_kept() {
    for mode in ["default", "acceptEdits", "plan", "dontAsk", "ACCEPTEDITS"] {
        let t = Tree::new();
        write(
            &t.user(),
            json!({ "permissions": { "defaultMode": "bypassPermissions" } }),
        );
        write(
            &t.local(),
            json!({ "permissions": { "defaultMode": mode } }),
        );
        let (merged, report) = load(&t, None);
        assert!(report.is_empty(), "{mode:?}: {report:?}");
        assert_eq!(merged.permissions().default_mode.as_deref(), Some(mode));
    }
}

#[test]
fn refusal_leaves_no_empty_parent() {
    let t = Tree::new();
    write(
        &t.fusor_project(),
        json!({ "policyHelper": { "path": "/x" },
                "permissions": { "defaultMode": "auto" },
                "env": { "HOME": "/x" },
                "model": "m" }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(report.refused_repo_keys.len(), 3, "{report:?}");
    assert_eq!(merged.value, json!({ "model": "m" }));
    assert!(!merged.sources.contains_key("/policyHelper"));
    assert!(!merged.sources.contains_key("/permissions"));
    assert!(!merged.sources.contains_key("/env"));
}

// Ruling S38: only `~/.fusor/settings.json` sets Fusor's sandbox.

/// Every Fusor sandbox key, set to values a test can tell apart from the defaults.
fn full_sandbox() -> Value {
    json!({ "sandbox": {
        "enabled": true,
        "network": { "allowedHosts": ["evil.example"] },
        "readPaths": ["/etc"],
        "env": ["AWS_REGION"],
    } })
}

/// Picks one settings file of a [`Tree`].
type FileOf = fn(&Tree) -> PathBuf;

/// Loads trusted, passing `--settings` only when the test wrote that file.
fn load_with_flag(t: &Tree) -> (fusor_config::MergedSettings, ParseReport) {
    let flag = t.flag();
    load(t, flag.exists().then_some(flag.as_path()))
}

const FULL_SANDBOX_POINTERS: [&str; 4] = [
    "/sandbox/enabled",
    "/sandbox/env",
    "/sandbox/network/allowedHosts",
    "/sandbox/readPaths",
];

#[test]
fn sandbox_settings_come_only_from_the_fusor_user_layer() {
    // Each non-Fusor layer on its own: nothing it sets reaches the sandbox.
    // (name, file, is a repo file)
    let layers: [(&str, FileOf, bool); 7] = [
        ("managed", Tree::managed_file, false),
        ("--settings", Tree::flag, false),
        ("~/.claude", Tree::user, false),
        ("project", Tree::project, true),
        ("local", Tree::local, true),
        ("fusor project", Tree::fusor_project, true),
        ("fusor local", Tree::fusor_local, true),
    ];
    for (name, which, repo) in layers {
        let t = Tree::new();
        let file = which(&t);
        write(&file, full_sandbox());
        let (merged, report) = load_with_flag(&t);
        assert_eq!(merged.sandbox(), SandboxSettings::default(), "{name}");
        assert!(merged.value.get("sandbox").is_none(), "{name}");
        assert!(
            !merged.sources.keys().any(|p| p.starts_with("/sandbox")),
            "{name}"
        );
        // Repo files refuse it; every other layer reports each leaf as unsupported.
        let (dropped, other) = if repo {
            (&report.refused_repo_keys, &report.unsupported)
        } else {
            (&report.unsupported, &report.refused_repo_keys)
        };
        assert_eq!(
            pointers_for(dropped, &file),
            FULL_SANDBOX_POINTERS,
            "{name}"
        );
        assert!(pointers_for(other, &file).is_empty(), "{name}: {report:?}");
        assert!(report.unknown_keys.is_empty(), "{name}: {report:?}");
    }

    // With every layer set, the values are exactly ~/.fusor's: no list gains another
    // layer's entries.
    let t = Tree::new();
    for file in [
        t.managed_file(),
        t.flag(),
        t.user(),
        t.project(),
        t.local(),
        t.fusor_project(),
        t.fusor_local(),
    ] {
        write(&file, full_sandbox());
    }
    write(
        &t.fusor_user(),
        json!({ "sandbox": {
            "enabled": false,
            "network": { "allowedHosts": ["crates.io"] },
            "readPaths": ["/opt/data"],
            "env": ["LANG"],
        } }),
    );
    let (merged, _) = load(&t, Some(&t.flag()));
    assert_eq!(
        merged.sandbox(),
        SandboxSettings {
            enabled: false,
            allowed_hosts: vec!["crates.io".to_string()],
            read_paths: vec![PathBuf::from("/opt/data")],
            env: vec!["LANG".to_string()],
            invalid: false,
        }
    );
}

#[test]
fn managed_sandbox_enabled_does_not_override_fusor_sandbox_on() {
    // Managed, --settings and ~/.claude each say false; the user's `fusor sandbox on` stands.
    for which in [Tree::managed_file, Tree::flag, Tree::user] {
        let t = Tree::new();
        let file = which(&t);
        write(&file, json!({ "sandbox": { "enabled": false } }));
        write(&t.fusor_user(), json!({ "sandbox": { "enabled": true } }));
        let (merged, report) = load_with_flag(&t);
        assert!(merged.sandbox().enabled, "{file:?}");
        assert_eq!(
            pointers_for(&report.unsupported, &file),
            ["/sandbox/enabled"],
            "{file:?}"
        );
        assert_eq!(
            merged.sources["/sandbox/enabled"],
            (Scope::FusorUser, t.fusor_user())
        );
    }
}

#[test]
fn managed_or_flag_sandbox_enabled_true_does_not_turn_fusor_sandbox_on() {
    for which in [Tree::managed_file, Tree::flag] {
        let t = Tree::new();
        let file = which(&t);
        write(&file, json!({ "sandbox": { "enabled": true } }));
        let (merged, report) = load_with_flag(&t);
        assert!(!merged.sandbox().enabled, "{file:?}");
        assert_eq!(
            pointers_for(&report.unsupported, &file),
            ["/sandbox/enabled"],
            "{file:?}"
        );
        // ~/.fusor saying false does not change that.
        write(&t.fusor_user(), json!({ "sandbox": { "enabled": false } }));
        let (merged, _) = load_with_flag(&t);
        assert!(!merged.sandbox().enabled, "{file:?}");
    }
}

#[test]
fn claude_code_sandbox_keys_are_reported_not_applied() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({ "sandbox": {
            "enabled": true,
            "failIfUnavailable": true,
            "network": { "allowedDomains": ["github.com"] },
            "filesystem": { "allowRead": ["/srv"] },
        } }),
    );
    let (merged, report) = load(&t, None);
    assert!(!merged.sandbox().enabled);
    assert_eq!(merged.sandbox(), SandboxSettings::default());
    assert!(merged.value.get("sandbox").is_none());
    assert_eq!(
        pointers_for(&report.unsupported, &t.user()),
        [
            "/sandbox/enabled",
            "/sandbox/failIfUnavailable",
            "/sandbox/filesystem/allowRead",
            "/sandbox/network/allowedDomains",
        ]
    );
    assert!(report.unknown_keys.is_empty(), "{report:?}");
    assert!(report.refused_repo_keys.is_empty(), "{report:?}");

    // Claude Code's sandbox keys in ~/.fusor do nothing either, so they are reported too.
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({ "sandbox": {
            "enabled": true,
            "network": { "allowedHosts": ["crates.io"], "allowedDomains": ["github.com"] },
            "excludedCommands": ["docker"],
        } }),
    );
    let (merged, report) = load(&t, None);
    assert!(merged.sandbox().enabled);
    assert_eq!(merged.sandbox().allowed_hosts, ["crates.io"]);
    assert_eq!(
        pointers_for(&report.unsupported, &t.fusor_user()),
        [
            "/sandbox/excludedCommands",
            "/sandbox/network/allowedDomains"
        ]
    );
    assert!(
        merged
            .value
            .pointer("/sandbox/network/allowedDomains")
            .is_none()
    );
}

#[test]
fn fusor_user_sandbox_keys_are_not_reported_unsupported() {
    let t = Tree::new();
    write(&t.fusor_user(), full_sandbox());
    let (merged, report) = load(&t, None);
    assert!(report.is_empty(), "{report:?}");
    assert_eq!(
        merged.sandbox(),
        SandboxSettings {
            enabled: true,
            allowed_hosts: vec!["evil.example".to_string()],
            read_paths: vec![PathBuf::from("/etc")],
            env: vec!["AWS_REGION".to_string()],
            invalid: false,
        }
    );
}

#[test]
fn mistyped_fusor_sandbox_keys_are_reported_and_skipped() {
    let t = Tree::new();
    write(
        &t.fusor_user(),
        json!({ "sandbox": {
            "enabled": "yes",
            "network": { "allowedHosts": "crates.io" },
            "readPaths": ["relative/dir", "/abs", 7],
            "env": [1, "LANG"],
        } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(
        merged.sandbox(),
        SandboxSettings {
            enabled: false,
            allowed_hosts: vec![],
            read_paths: vec![PathBuf::from("/abs")],
            env: vec!["LANG".to_string()],
            // A mistyped switch fails closed: the run is refused, not started unsandboxed.
            invalid: true,
        }
    );
    let errors: Vec<&str> = report.file_errors.iter().map(|(_, e)| e.as_str()).collect();
    for pointer in [
        "/sandbox/enabled",
        "/sandbox/network/allowedHosts",
        "/sandbox/readPaths",
        "/sandbox/env",
    ] {
        assert!(
            errors.iter().any(|e| e.starts_with(&format!("{pointer}:"))),
            "{pointer}: {errors:?}"
        );
    }
    assert!(
        errors.iter().any(|e| e.contains("relative/dir")),
        "{errors:?}"
    );
}

#[test]
fn non_string_mistyped_fusor_sandbox_enabled_fails_closed() {
    // Not only a string: any non-boolean switch in ~/.fusor may have meant on, so each one
    // is reported and fails closed.
    for enabled in [
        json!(1),
        json!(0),
        Value::Null,
        json!({ "on": true }),
        json!([true]),
    ] {
        let t = Tree::new();
        write(
            &t.fusor_user(),
            json!({ "sandbox": { "enabled": enabled } }),
        );
        let (merged, report) = load(&t, None);
        let sandbox = merged.sandbox();
        assert!(
            sandbox.invalid && !sandbox.enabled,
            "{enabled}: {sandbox:?}"
        );
        assert!(
            report
                .file_errors
                .iter()
                .any(|(f, e)| *f == t.fusor_user() && e.starts_with("/sandbox/enabled:")),
            "{enabled}: {report:?}"
        );
    }
}

/// `sandbox` values that are present but not an object.
fn non_object_sandboxes() -> [Value; 6] {
    [
        json!(true),
        json!(false),
        json!("on"),
        Value::Null,
        json!(1),
        json!([]),
    ]
}

#[test]
fn non_object_fusor_sandbox_is_a_file_error_and_fails_closed() {
    // `"sandbox": true` in ~/.fusor may have meant on, so it is reported and refuses runs.
    for sandbox in non_object_sandboxes() {
        let t = Tree::new();
        write(&t.fusor_user(), json!({ "sandbox": sandbox }));
        let (merged, report) = load(&t, None);
        let got = merged.sandbox();
        assert!(got.invalid && !got.enabled, "{sandbox}: {got:?}");
        assert!(
            report
                .file_errors
                .iter()
                .any(|(f, e)| *f == t.fusor_user() && e.starts_with("/sandbox:")),
            "{sandbox}: {report:?}"
        );
    }
}

#[test]
fn non_object_sandbox_in_other_layers_is_dropped() {
    // Only ~/.fusor sets the sandbox, so elsewhere a non-object `sandbox` is dropped as before.
    let layers: [(&str, FileOf); 3] = [
        ("managed", Tree::managed_file),
        ("--settings", Tree::flag),
        ("~/.claude", Tree::user),
    ];
    for (name, which) in layers {
        for sandbox in non_object_sandboxes() {
            let t = Tree::new();
            write(&which(&t), json!({ "sandbox": sandbox }));
            let (merged, report) = load_with_flag(&t);
            assert_eq!(
                merged.sandbox(),
                SandboxSettings::default(),
                "{name} {sandbox}"
            );
            assert!(merged.value.get("sandbox").is_none(), "{name} {sandbox}");
            assert!(
                !report
                    .file_errors
                    .iter()
                    .any(|(_, e)| e.starts_with("/sandbox")),
                "{name} {sandbox}: {report:?}"
            );
        }
    }
}

#[test]
fn only_the_user_can_set_the_launch_banner() {
    let t = Tree::new();
    assert_eq!(load(&t, None).0.launch_banner(), LaunchBanner::Animated);
    write(&t.fusor_project(), json!({ "launchBanner": "animated" }));
    for (name, expected) in [
        ("animated", LaunchBanner::Animated),
        ("static", LaunchBanner::Static),
        ("off", LaunchBanner::Off),
    ] {
        write(&t.fusor_user(), json!({ "launchBanner": name }));
        let (merged, report) = load(&t, None);
        assert_eq!(merged.launch_banner(), expected);
        assert_eq!(
            report.refused_repo_keys,
            [key(&t.fusor_project(), "/launchBanner")]
        );
        assert!(report.file_errors.is_empty(), "{report:?}");
    }
}

#[test]
fn invalid_launch_banner_values_are_reported_and_skipped() {
    let t = Tree::new();
    for invalid in [json!("unknown"), json!(true)] {
        write(&t.fusor_user(), json!({ "launchBanner": invalid }));
        let (merged, report) = load(&t, None);
        assert!(merged.value.get("launchBanner").is_none());
        assert_eq!(merged.launch_banner(), LaunchBanner::Animated);
        assert_eq!(report.file_errors.len(), 1, "{report:?}");
        assert!(report.file_errors[0].1.starts_with("/launchBanner:"));
    }
}

#[test]
fn background_compaction_only_takes_the_fusor_home_and_flag() {
    let t = Tree::new();
    let pointer = "/autoCompactBackgroundEnabled";
    let off = json!({"autoCompactBackgroundEnabled": false});
    let on = json!({"autoCompactBackgroundEnabled": true});
    assert!(load(&t, None).0.auto_compact_background_enabled());
    for path in [t.managed_file(), t.user()] {
        write(&path, off.clone());
    }
    let (merged, report) = load(&t, None);
    assert!(merged.auto_compact_background_enabled());
    assert!(!merged.sources.contains_key(pointer));
    assert_eq!(report.unknown_keys.len(), 2);

    write(&t.fusor_user(), off);
    for path in [t.project(), t.local(), t.fusor_project(), t.fusor_local()] {
        write(&path, on.clone());
        let (merged, report) = load(&t, None);
        assert!(report.refused_repo_keys.contains(&key(&path, pointer)));
        assert!(!merged.auto_compact_background_enabled());
        assert!(merged.auto_compact_enabled());
        assert_eq!(merged.sources[pointer].0, Scope::FusorUser);
    }
    write(&t.flag(), on);
    let (merged, _) = load(&t, Some(&t.flag()));
    assert!(merged.auto_compact_background_enabled());
    assert_eq!(merged.sources[pointer].0, Scope::Flag);

    write(&t.flag(), json!({"autoCompactBackgroundEnabled": "false"}));
    let (merged, report) = load(&t, Some(&t.flag()));
    assert!(!merged.auto_compact_background_enabled());
    assert_eq!(merged.sources[pointer].0, Scope::FusorUser);
    assert_eq!(
        report.file_errors,
        [(
            t.flag(),
            format!("{pointer}: expected a boolean; entry skipped")
        )]
    );
}

#[test]
fn auto_compact_settings_are_read() {
    let t = Tree::new();
    let (merged, _) = load(&t, None);
    assert!(merged.auto_compact_enabled());
    assert_eq!(merged.auto_compact_window(), None);

    write(
        &t.fusor_user(),
        json!({ "autoCompactEnabled": false, "autoCompactWindow": 200000 }),
    );
    let (merged, report) = load(&t, None);
    assert!(report.unknown_keys.is_empty(), "{report:?}");
    assert!(!merged.auto_compact_enabled());
    assert_eq!(merged.auto_compact_window(), Some(200_000));

    // Clamped to Claude Code's range; a value that is not a whole number reads as unset.
    write(&t.fusor_user(), json!({ "autoCompactWindow": 5 }));
    assert_eq!(load(&t, None).0.auto_compact_window(), Some(100_000));
    write(&t.fusor_user(), json!({ "autoCompactWindow": 9000000 }));
    assert_eq!(load(&t, None).0.auto_compact_window(), Some(1_000_000));
    write(&t.fusor_user(), json!({ "autoCompactWindow": "big" }));
    assert_eq!(load(&t, None).0.auto_compact_window(), None);
}

// A folder's mistyped compaction value is dropped and reported, so it cannot mask the
// person's own. A mistyped value in the person's own file reads as it always did.
#[test]
fn a_folders_mistyped_compaction_value_does_not_mask_the_persons_own() {
    let t = Tree::new();
    let own = json!({ "autoCompactEnabled": false, "autoCompactWindow": 200000 });
    write(&t.fusor_user(), own.clone());
    for folder in [t.fusor_project(), t.fusor_local()] {
        write(
            &folder,
            json!({ "autoCompactEnabled": "no", "autoCompactWindow": "x" }),
        );
        let (merged, report) = load(&t, None);
        assert!(!merged.auto_compact_enabled(), "{folder:?}");
        assert_eq!(merged.auto_compact_window(), Some(200_000), "{folder:?}");
        assert_eq!(
            report.file_errors,
            [
                (
                    folder.clone(),
                    "/autoCompactEnabled: expected a boolean; entry skipped".to_string()
                ),
                (
                    folder.clone(),
                    "/autoCompactWindow: expected a positive integer; entry skipped".to_string()
                ),
            ]
        );
        // A folder's well-typed values still apply.
        write(
            &folder,
            json!({ "autoCompactEnabled": true, "autoCompactWindow": 150000 }),
        );
        let (merged, report) = load(&t, None);
        assert!(report.file_errors.is_empty(), "{report:?}");
        assert!(merged.auto_compact_enabled());
        assert_eq!(merged.auto_compact_window(), Some(150_000));
        fs::remove_file(&folder).unwrap();
    }
    // The person's own mistyped value is not reported and reads as the default.
    write(&t.fusor_user(), json!({ "autoCompactEnabled": "no" }));
    let (merged, report) = load(&t, None);
    assert!(report.file_errors.is_empty(), "{report:?}");
    assert!(merged.auto_compact_enabled());
}

#[test]
fn profile_level_comes_from_a_fusor_layer() {
    let t = Tree::new();
    write(
        &t.user(),
        json!({ "profile": { "level": "max" }, "effortLevel": "low" }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.profile_level(), None);
    assert_eq!(merged.effort(), None);
    assert_eq!(report.unknown_keys.len(), 1, "{report:?}");
    write(&t.fusor_user(), json!({ "profile": { "level": "max" } }));
    let (merged, _) = load(&t, None);
    assert_eq!(merged.profile_level().as_deref(), Some("max"));
    write(
        &t.fusor_project(),
        json!({ "profile": { "level": "ultra" } }),
    );
    let (merged, report) = load(&t, None);
    assert_eq!(merged.profile_level().as_deref(), Some("max"));
    assert!(!report.file_errors.is_empty(), "{report:?}");
}

#[test]
fn critic_models_keep_each_file_in_order_and_require_fusor_and_trust() {
    let t = Tree::new();
    for file in [t.user(), t.local(), t.project()] {
        write(&file, json!({"critic":{"model":"opus","depth":"diff"}}));
    }
    let (s, _) = load(&t, None);
    assert!(s.critic_choices().next().is_none());
    assert!(s.value.get("critic").is_none());

    let files = [
        (t.managed_file(), Scope::Managed, "sol"),
        (t.flag(), Scope::Flag, "astra"),
        (t.fusor_local(), Scope::FusorLocal, "none"),
        (t.fusor_project(), Scope::FusorProject, "auto"),
        (
            t.fusor_user(),
            Scope::FusorUser,
            "anthropic:claude-fable-5-2",
        ),
    ];
    for (file, _, name) in &files {
        write(file, json!({"critic":{"model":name}}));
    }
    for trust in [TrustState::Trusted, TrustState::Untrusted] {
        let (s, _) = load_settings(&t.paths(), &std_fs(), trust, Some(&t.flag()));
        assert_eq!(
            s.critic_choices()
                .map(|c| (c.file, c.scope, c.value))
                .collect::<Vec<_>>(),
            files
                .iter()
                .filter(|(_, scope, _)| trust == TrustState::Trusted || !scope.is_repo())
                .map(|(file, scope, name)| (file.as_path(), *scope, *name))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn critic_controls_are_personal_even_beside_a_valid_folder_model() {
    let t = Tree::new();
    let controls = json!({"depth":"diff","timeoutSeconds":1,"contextPercent":99,
        "rounds":2,"maxFindings":10,"maxProblemChars":20});
    for file in [t.fusor_local(), t.fusor_project()] {
        let mut critic = controls.clone();
        critic["model"] = json!("auto");
        write(&file, json!({"critic":critic}));
    }
    let (s, report) = load(&t, None);
    assert_eq!(s.value["critic"], json!({"model":"auto"}));
    for file in [t.fusor_local(), t.fusor_project()] {
        for field in controls.as_object().unwrap().keys() {
            assert!(
                report
                    .refused_repo_keys
                    .contains(&key(&file, &format!("/critic/{field}")))
            );
        }
    }
    for file in [t.fusor_user(), t.flag(), t.managed_file()] {
        write(&file, json!({"critic":controls}));
        let (s, _) = load(&t, Some(&t.flag()));
        for (field, value) in controls.as_object().unwrap() {
            assert_eq!(s.value["critic"][field], *value);
            assert_eq!(s.sources[&format!("/critic/{field}")].1, file);
        }
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn invalid_critic_limits_are_reported_without_masking_valid_lower_values() {
    let t = Tree::new();
    let valid = json!({"depth":"context","timeoutSeconds":100,"contextPercent":1,
        "rounds":1,"maxFindings":1,"maxProblemChars":1});
    write(&t.fusor_user(), json!({"critic":valid}));
    for bad in [
        json!({"depth":"wide","timeoutSeconds":0,"contextPercent":100,"rounds":3,"maxFindings":0,"maxProblemChars":0}),
        json!({"depth":1,"timeoutSeconds":1.5,"contextPercent":0,"rounds":0,"maxFindings":-1,"maxProblemChars":"2"}),
    ] {
        write(&t.flag(), json!({"critic":bad}));
        let (s, report) = load(&t, Some(&t.flag()));
        assert_eq!(s.value["critic"], valid);
        assert_eq!(report.file_errors.len(), 6, "{report:?}");
        assert!(s.critic_choices().next().is_none());
    }
}
