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
const FUSOR: &str = ".fusor/settings.json";
const PROJECT: &str = ".claude/settings.json";

#[test]
fn a_local_default_cannot_hide_the_mode_accepted_if_untracked() {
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
    assert!(rules.counted(true).is_empty());
    assert_eq!(rules.counted(false), BTreeSet::from([Mode("acceptEdits")]));
    assert_eq!(rules.shown(), [(Mode("acceptEdits"), PROJECT)]);
}

#[test]
fn a_rule_moved_to_another_file_is_the_same_rule() {
    let (_dir, paths, fs) = tree();
    let root = &paths.project_root;
    fs::write(root.join(PROJECT), r#"{"permissions":{"allow":["Read"]}}"#).unwrap();
    let before = folder_rules(&paths, &fs).counted(true);
    fs::rename(root.join(PROJECT), root.join(FUSOR)).unwrap();
    let now = folder_rules(&paths, &fs).counted(true);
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
            (Allow("Bash(ls)".into()), PROJECT),
            (Allow("Bash".into()), PROJECT),
            (Allow("Read".into()), LOCAL),
            (Allow(" Unknown ".into()), LOCAL),
            (Mode("acceptEdits"), FUSOR),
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
    assert!(folder_rules(&paths, &fs).counted(true).is_empty());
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
    assert!(rules.counted(true).is_empty());
    assert_eq!(rules.report.file_errors.len(), 1);
}

#[test]
fn the_local_file_counts_only_when_asked() {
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
    assert_eq!(rules.counted(false), BTreeSet::from([Mode("plan")]));
    assert_eq!(
        rules.counted(true),
        BTreeSet::from([Allow("Bash".into()), Mode("dontAsk")])
    );
    assert_eq!(rules.shown().last(), Some(&(Mode("dontAsk"), LOCAL)));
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
    assert_eq!(rules.counted(true), rules.counted(false));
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
        assert_eq!(rules.counted(true), applied);
    };
    for file in [LOCAL, FUSOR, PROJECT] {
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
