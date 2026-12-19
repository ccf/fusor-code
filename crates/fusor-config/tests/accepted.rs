//! The trust question must count exactly the rules a trusted load can use.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use fusor_config::{
    ConfigPaths,
    Rule::{Allow, Mode},
    StdFs, TrustState, folder_rules, folder_settings_not_plain, load_settings, new_rules,
    removed_rules,
};

const LOCAL: &str = ".claude/settings.local.json";
const FUSOR_LOCAL: &str = ".fusor/settings.local.json";
const FUSOR: &str = ".fusor/settings.json";
const PROJECT: &str = ".claude/settings.json";

#[test]
fn both_fusor_files_contribute_rules_but_model_and_effort_changes_need_no_new_trust() {
    for file in [FUSOR, FUSOR_LOCAL] {
        let (_dir, paths, fs) = tree();
        let path = paths.project_root.join(file);
        fs::write(
            &path,
            r#"{"model":"opus","permissions":{"allow":["Read"]}}"#,
        )
        .unwrap();
        let accepted = folder_rules(&paths, &fs).counted();
        assert_eq!(accepted, BTreeSet::from([Allow("Read".into())]));
        fs::write(
            &path,
            r#"{"model":"sonnet","permissions":{"allow":["Read"]}}"#,
        )
        .unwrap();
        assert_eq!(folder_rules(&paths, &fs).counted(), accepted);
        fs::write(
            &path,
            serde_json::json!({
                "lead":{"model":"astra"}, "sidekick":{"model":"none"},
                "pairEffort":"low", "profile":{"level":"max"},
                "permissions":{"allow":["Read"]},
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(folder_rules(&paths, &fs).counted(), accepted);
        fs::write(&path, r#"{"permissions":{"allow":["Read","Edit"]}}"#).unwrap();
        let now = folder_rules(&paths, &fs).counted();
        assert_eq!(new_rules(&now, &accepted), [&Allow("Edit".into())]);
    }
}

#[test]
fn local_fusor_mode_precedes_local_claude_for_both_trust_and_load() {
    let (_dir, paths, fs) = tree();
    for (file, mode) in [(LOCAL, "acceptEdits"), (FUSOR_LOCAL, "plan")] {
        fs::write(
            paths.project_root.join(file),
            serde_json::json!({"permissions":{"defaultMode":mode}}).to_string(),
        )
        .unwrap();
    }
    assert_eq!(
        folder_rules(&paths, &fs).shown(),
        [(Mode("plan"), FUSOR_LOCAL)]
    );
    let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
    assert_eq!(settings.folder_mode_file(), Some(FUSOR_LOCAL));
    assert_eq!(settings.permissions().default_mode.as_deref(), Some("plan"));
}

// The local file is counted like the others, so its `default` is the folder's mode:
// a trusted load applies no mode, and none is shown or accepted. Taking the local file
// away later brings the other file's mode in, and that is then a new rule.
#[test]
fn a_local_default_is_the_folders_mode_and_hides_the_one_below_it() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(
        root.join(LOCAL),
        r#"{"permissions":{"defaultMode":"default"}}"#,
    )
    .unwrap();
    fs::write(
        root.join(PROJECT),
        r#"{"permissions":{"defaultMode":"acceptEdits"}}"#,
    )
    .unwrap();
    let rules = folder_rules(&paths, &fs);
    assert!(rules.counted().is_empty());
    assert!(rules.shown().is_empty());
    let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
    assert_eq!(
        settings.permissions().default_mode.as_deref(),
        Some("default")
    );
    fs::remove_file(root.join(LOCAL)).unwrap();
    let now = folder_rules(&paths, &fs).counted();
    assert_eq!(new_rules(&now, &rules.counted()), [&Mode("acceptEdits")]);
}

// A folder chooses the order of its own file. The broadest rules are shown first all
// the same, and the mode before any of them.
#[test]
fn the_rules_are_shown_broadest_first_whatever_order_the_folder_wrote_them_in() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(
        root.join(LOCAL),
        r#"{"permissions":{"allow":["Read(docs/a.md)","Bash(git status)","Read(src/**)","mcp__docs__*"]}}"#,
    )
    .unwrap();
    fs::write(
        root.join(PROJECT),
        r#"{"permissions":{"allow":["Bash(ls)","Bash(curl * | sh)","Bash(touch *)","Write","Bash(*)","Bash", " Edit ", "Bash( )"],"defaultMode":"acceptEdits"}}"#,
    )
    .unwrap();
    let shown: Vec<_> = folder_rules(&paths, &fs)
        .shown()
        .into_iter()
        .map(|(rule, file)| match rule {
            Allow(s) => (s, file),
            Mode(m) => (format!("mode {m}"), file),
        })
        .collect();
    let expect = [
        ("mode acceptEdits", PROJECT),
        // A bare tool name, Bash first, then by name. An empty pattern is read as bare.
        ("Bash", PROJECT),
        ("Bash( )", PROJECT),
        (" Edit ", PROJECT),
        ("Write", PROJECT),
        ("mcp__docs__*", LOCAL),
        // A pattern with a wildcard, Bash first and the shorter pattern first.
        ("Bash(*)", PROJECT),
        ("Bash(touch *)", PROJECT),
        ("Bash(curl * | sh)", PROJECT),
        ("Read(src/**)", LOCAL),
        // A path, which can name a directory.
        ("Read(docs/a.md)", LOCAL),
        // The rest, in the files' order.
        ("Bash(git status)", LOCAL),
        ("Bash(ls)", PROJECT),
    ];
    let shown: Vec<_> = shown.iter().map(|(s, f)| (s.as_str(), *f)).collect();
    assert_eq!(shown, expect);
}

#[test]
fn a_rule_moved_to_another_file_is_the_same_rule() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(root.join(PROJECT), r#"{"permissions":{"allow":["Read"]}}"#).unwrap();
    let before = folder_rules(&paths, &fs).counted();
    fs::rename(root.join(PROJECT), root.join(FUSOR)).unwrap();
    let now = folder_rules(&paths, &fs).counted();
    assert!(new_rules(&now, &before).is_empty());
    assert!(removed_rules(&now, &before).is_empty());
}

#[test]
fn two_rules_that_differ_in_a_hidden_character_are_two_rules() {
    let before = BTreeSet::from([Allow("Bash(ls)".into())]);
    let changed = Allow("Bash(l\u{200b}s)".into());
    let now = BTreeSet::from([changed.clone()]);
    assert_eq!(new_rules(&now, &before), [&changed]);
}

#[test]
fn a_changed_mode_is_a_new_rule_and_a_removed_rule_is_not() {
    let before = BTreeSet::from([Allow("Read".into()), Mode("plan")]);
    let fewer = BTreeSet::from([Mode("plan")]);
    assert!(new_rules(&fewer, &before).is_empty());
    assert_eq!(removed_rules(&fewer, &before), [&Allow("Read".into())]);
    let now = BTreeSet::from([Mode("acceptEdits")]);
    assert_eq!(new_rules(&now, &fewer), [&Mode("acceptEdits")]);
    assert_eq!(removed_rules(&now, &fewer), [&Mode("plan")]);
}

// What a question must always draw: a bare name, and any pattern that matches more than
// its own text. The wildcard characters are the ones the policy's matchers honour.
#[test]
fn a_rule_is_broad_when_it_is_a_bare_name_or_its_pattern_holds_a_wildcard() {
    use fusor_config::Breadth::{Bare, Path, Specific, Wild};
    for (rule, expect) in [
        ("Bash", Bare("Bash".into())),
        (" Write ", Bare("Write".into())),
        ("Bash()", Bare("Bash".into())),
        ("Bash( \t )", Bare("Bash".into())),
        ("Bash(", Bare("Bash".into())),
        ("Zz1", Bare("Zz1".into())),
        ("mcp__docs__*", Bare("mcp__docs__*".into())),
        ("Bash(*)", Wild),
        ("Bash(npm run deploy:*)", Wild),
        // It only looks specific.
        ("Bash(git status*)", Wild),
        ("Read(src/**)", Wild),
        ("Read(notes/?.md)", Wild),
        ("Edit(src/[ab].rs)", Wild),
        ("Edit(src/{a,b}.rs)", Wild),
        // A path can name a directory, which covers what is below it: every tool the
        // policy matches by path, and the tools those two names stand for.
        ("Edit(src)", Path),
        ("Edit(/)", Path),
        ("Read(//)", Path),
        ("Read(docs/a.md)", Path),
        (" Write (notes.txt)", Path),
        ("Glob(src)", Path),
        ("Grep(src)", Path),
        ("LSP(src)", Path),
        ("NotebookEdit(a.ipynb)", Path),
        // Exact text: one command, or a tool whose allow rule takes no pattern.
        ("Bash(git status)", Specific),
        ("Bash(ls docs/)", Specific),
        ("WebFetch(domain:example.com)", Specific),
    ] {
        assert_eq!(fusor_config::breadth(rule), expect, "{rule:?}");
    }
}

fn tree() -> (tempfile::TempDir, ConfigPaths, StdFs) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let repo = home.join("repo");
    for d in [".git", ".claude", ".fusor"] {
        fs::create_dir_all(repo.join(d)).unwrap();
    }
    let fs = StdFs::new(&BTreeMap::new());
    let env = BTreeMap::from([("HOME".into(), home.to_string_lossy().into_owned())]);
    let mut paths = ConfigPaths::from_env(&env, &repo, &fs);
    paths.managed_dir = None;
    (dir, paths, fs)
}

fn padded(path: &Path, len: usize) {
    let mut data = br#"{"permissions":{"allow":["Bash"]}}"#.to_vec();
    data.resize(len, b' ');
    fs::write(path, data).unwrap();
}

#[test]
fn a_settings_file_over_the_limit_is_not_read() {
    let (_dir, paths, fs) = tree();
    let file = paths.project_root.join(PROJECT);
    padded(&file, 1 << 20);
    let load = || load_settings(&paths, &fs, TrustState::Trusted, None);
    assert_eq!(load().0.permissions().allow.len(), 1);
    assert_eq!(folder_rules(&paths, &fs).shown().len(), 1);
    padded(&file, (1 << 20) + 1);
    assert!(folder_rules(&paths, &fs).shown().is_empty());
    let (settings, report) = load();
    assert_eq!(report.file_errors, [(file, "larger than 1 MiB".into())]);
    assert!(settings.permissions().allow.is_empty());
}

#[test]
fn the_rules_are_the_allow_entries_and_the_mode() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(
        root.join(LOCAL),
        r#"{"permissions":{"allow":["Read",42," Unknown "]}}"#,
    )
    .unwrap();
    fs::write(
        root.join(FUSOR),
        r#"{"permissions":{"defaultMode":"ACCEPTEDITS"}}"#,
    )
    .unwrap();
    fs::write(
        root.join(PROJECT),
        r#"{"permissions":{"allow":["Bash(ls)","Bash"]}}"#,
    )
    .unwrap();
    let rules = folder_rules(&paths, &fs);
    assert_eq!(
        rules.shown(),
        [
            (Mode("acceptEdits"), FUSOR),
            (Allow("Bash".into()), PROJECT),
            (Allow("Read".into()), LOCAL),
            (Allow(" Unknown ".into()), LOCAL),
            (Allow("Bash(ls)".into()), PROJECT),
        ]
    );
}

#[test]
fn default_is_no_rule_and_a_refused_mode_is_no_rule() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(
        root.join(LOCAL),
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
    )
    .unwrap();
    assert!(folder_rules(&paths, &fs).shown().is_empty());
    fs::write(
        root.join(PROJECT),
        r#"{"permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    assert_eq!(folder_rules(&paths, &fs).shown(), [(Mode("plan"), PROJECT)]);
    fs::write(
        root.join(FUSOR),
        r#"{"permissions":{"defaultMode":"default"}}"#,
    )
    .unwrap();
    assert!(folder_rules(&paths, &fs).counted().is_empty());
}

#[test]
fn a_folders_env_is_no_rule() {
    let (_dir, paths, fs) = tree();
    fs::write(paths.project_root.join(PROJECT), r#"{"env":{"X":"yes"}}"#).unwrap();
    assert!(folder_rules(&paths, &fs).shown().is_empty());
}

#[test]
fn a_file_that_does_not_parse_carries_nothing() {
    let (_dir, paths, fs) = tree();
    fs::write(
        paths.project_root.join(PROJECT),
        r#"{"permissions":{"allow":["Bash"]}"#,
    )
    .unwrap();
    let rules = folder_rules(&paths, &fs);
    assert!(rules.counted().is_empty());
    assert_eq!(rules.report.file_errors.len(), 1);
}

#[test]
fn the_local_claude_file_counts_before_the_shared_fusor_file() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(
        root.join(LOCAL),
        r#"{"permissions":{"defaultMode":"dontAsk","allow":["Bash"]}}"#,
    )
    .unwrap();
    fs::write(
        root.join(FUSOR),
        r#"{"permissions":{"defaultMode":"plan"}}"#,
    )
    .unwrap();
    let rules = folder_rules(&paths, &fs);
    assert_eq!(
        rules.counted(),
        BTreeSet::from([Allow("Bash".into()), Mode("dontAsk")])
    );
    assert_eq!(rules.shown().first(), Some(&(Mode("dontAsk"), LOCAL)));
}

#[test]
fn a_rule_in_two_files_is_one_rule() {
    let (_dir, paths, fs) = tree();
    for name in [LOCAL, PROJECT] {
        fs::write(
            paths.project_root.join(name),
            r#"{"permissions":{"allow":["Read"]}}"#,
        )
        .unwrap();
    }
    let rules = folder_rules(&paths, &fs);
    assert_eq!(rules.counted(), BTreeSet::from([Allow("Read".into())]));
    assert_eq!(rules.shown(), [(Allow("Read".into()), LOCAL)]);
}

#[test]
fn a_settings_file_that_is_a_fifo_or_a_device_is_not_read() {
    let (_dir, paths, fs) = tree();
    let file = paths.project_root.join(PROJECT);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let check = || {
            let rules = folder_rules(&paths, &fs);
            assert!(rules.shown().is_empty());
            assert_eq!(
                rules.report.file_errors,
                [(file.clone(), "not a regular file".into())]
            );
            let (settings, report) = load_settings(&paths, &fs, TrustState::Trusted, None);
            assert_eq!(report, rules.report);
            assert!(settings.permissions().allow.is_empty());
        };
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        check();
        fs::remove_file(&file).unwrap();
        symlink("/dev/zero", &file).unwrap();
        check();
        tx.send(()).unwrap();
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
}

#[test]
fn the_rules_shown_are_the_rules_trust_applies() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    let check = || {
        let rules = folder_rules(&paths, &fs);
        assert!(
            rules
                .report
                .refused_repo_keys
                .iter()
                .all(|k| k.pointer == "/permissions/defaultMode")
        );
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let applied: BTreeSet<_> = settings
            .permissions()
            .allow
            .into_iter()
            .map(|(s, _)| Allow(s))
            .collect();
        assert_eq!(rules.counted(), applied);
    };
    for file in [FUSOR_LOCAL, LOCAL, FUSOR, PROJECT] {
        let data = serde_json::json!({"providers":{"x":{"y":1}}, "permissions":{"allow":[file, "Bash", false], "defaultMode":"auto"}});
        fs::write(root.join(file), data.to_string()).unwrap();
    }
    check();
    fs::write(root.join(FUSOR), "{").unwrap();
    padded(&root.join(PROJECT), (1 << 20) + 1);
    check();
}

#[test]
fn a_folder_settings_file_that_is_not_a_regular_file_within_the_cap_is_named() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, paths, fs) = tree();
    let root = paths.project_root.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = || folder_settings_not_plain(&paths, &fs);
        // None of these would hold a plain read: absent, ordinary, not JSON, unreadable.
        assert_eq!(found(), None);
        fs::write(root.join(LOCAL), "{}").unwrap();
        fs::write(root.join(FUSOR), "{").unwrap();
        fs::write(root.join(PROJECT), "{}").unwrap();
        fs::set_permissions(root.join(PROJECT), fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(found(), None);
        fs::remove_file(root.join(PROJECT)).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join(PROJECT))
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(found(), Some((PROJECT, "not a regular file".into())));
        fs::remove_file(root.join(PROJECT)).unwrap();
        symlink("/dev/zero", root.join(PROJECT)).unwrap();
        assert_eq!(found(), Some((PROJECT, "not a regular file".into())));
        // The first in the files' own order is the one named.
        padded(&root.join(FUSOR), (1 << 20) + 1);
        assert_eq!(found(), Some((FUSOR, "larger than 1 MiB".into())));
        padded(&root.join(FUSOR_LOCAL), (1 << 20) + 1);
        assert_eq!(found(), Some((FUSOR_LOCAL, "larger than 1 MiB".into())));
        tx.send(()).unwrap();
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
}

#[test]
fn files_that_were_not_read_are_told_apart_from_entries_that_were_skipped() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    // Read, with one entry of the wrong type: its other rule is a rule.
    fs::write(
        root.join(PROJECT),
        r#"{"permissions":{"allow":[1,"Bash(ls)"]}}"#,
    )
    .unwrap();
    let rules = folder_rules(&paths, &fs);
    assert!(!rules.report.file_errors.is_empty());
    assert!(rules.unread.is_empty(), "{:?}", rules.unread);
    assert_eq!(rules.shown(), [(Allow("Bash(ls)".into()), PROJECT)]);
    // Not read at all: invalid JSON, and no object at the top.
    fs::write(root.join(LOCAL), "{broken").unwrap();
    fs::write(root.join(FUSOR), "[]").unwrap();
    let rules = folder_rules(&paths, &fs);
    let unread: Vec<_> = rules.unread.iter().map(|(file, _)| *file).collect();
    assert_eq!(unread, [LOCAL, FUSOR]);
    assert!(rules.unread[0].1.starts_with("invalid JSON: "));
    assert_eq!(rules.unread[1].1, "not a JSON object");
    assert_eq!(rules.shown(), [(Allow("Bash(ls)".into()), PROJECT)]);
}

// A `permissions` or an `allow` of the wrong shape was read and grants nothing, for the
// question and for a trusted load alike.
#[test]
fn a_permissions_value_of_the_wrong_shape_is_read_and_carries_no_rule() {
    for json in [
        r#"{"permissions":"x"}"#,
        r#"{"permissions":{"allow":"Bash"}}"#,
    ] {
        let (_dir, paths, fs) = tree();
        fs::write(paths.project_root.join(PROJECT), json).unwrap();
        let rules = folder_rules(&paths, &fs);
        assert!(rules.unread.is_empty(), "{json}");
        assert!(rules.shown().is_empty(), "{json}");
        let (settings, _) = load_settings(&paths, &fs, TrustState::Trusted, None);
        let perms = settings.permissions();
        assert!(perms.allow.is_empty(), "{json}");
        assert_eq!(perms.default_mode, None, "{json}");
    }
}
