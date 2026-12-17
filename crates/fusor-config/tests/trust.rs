//! The trust store: directory trust with the descendant rule, run grants, the file's
//! format and permissions, and failing closed on a bad file.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use fusor_config::{
    ContentKind, RecordLimit, Rule, TrustError, TrustState, TrustStore, TrustView, record_limit,
    too_broad,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const HASH: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// A temp tree with a Fusor home that does not exist yet and a few directories.
struct Tree {
    _dir: TempDir,
    root: PathBuf,
    home: PathBuf,
    fusor: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for d in ["work/proj/sub/deep", "work/project", "work/other"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let home = root.join("home");
        let fusor = home.join(".fusor");
        Self {
            _dir: dir,
            root,
            home,
            fusor,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn trust_file(&self) -> PathBuf {
        self.fusor.join("trust.json")
    }

    fn load(&self) -> TrustStore {
        TrustStore::load(&self.fusor, &self.home).unwrap()
    }

    /// Writes `trust.json` with mode 0600 under a mode 0700 Fusor home, whatever the umask.
    fn write_trust_file(&self, body: &str) {
        fs::create_dir_all(&self.fusor).unwrap();
        fs::set_permissions(&self.fusor, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(self.trust_file(), body).unwrap();
        fs::set_permissions(self.trust_file(), fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// A refused file is left as it is.
    fn load_err_keeps(&self, body: &str) -> bool {
        TrustStore::load(&self.fusor, &self.home).is_err()
            && fs::read_to_string(self.trust_file()).unwrap() == body
    }

    fn file_json(&self) -> Value {
        serde_json::from_slice(&fs::read(self.trust_file()).unwrap()).unwrap()
    }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn untrusted_by_default() {
    let t = Tree::new();
    let store = t.load();
    assert_eq!(store.state_for(&t.path("work/proj")), TrustState::Untrusted);
    assert_eq!(
        store.view().state_for(&t.path("work/proj")),
        TrustState::Untrusted
    );
    assert!(!t.fusor.exists(), "loading must not create the Fusor home");
}

#[test]
fn trusting_a_dir_covers_descendants_not_siblings() {
    let t = Tree::new();
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();
    for s in [&store, &t.load()] {
        assert_eq!(s.state_for(&t.path("work/proj")), TrustState::Trusted);
        assert_eq!(
            s.state_for(&t.path("work/proj/sub/deep")),
            TrustState::Trusted
        );
        // A sibling, including one whose name extends the trusted one.
        assert_eq!(s.state_for(&t.path("work/other")), TrustState::Untrusted);
        assert_eq!(s.state_for(&t.path("work/project")), TrustState::Untrusted);
        // Ancestors are not trusted by trusting a child.
        assert_eq!(s.state_for(&t.path("work")), TrustState::Untrusted);
        assert_eq!(s.state_for(&t.root), TrustState::Untrusted);
    }
}

#[test]
fn symlinked_path_resolves_before_lookup() {
    let t = Tree::new();
    symlink(t.path("work/proj"), t.path("link-to-proj")).unwrap();
    symlink(t.path("work/other"), t.path("work/proj/escape")).unwrap();
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();

    // A symlink to a trusted directory is trusted.
    assert_eq!(
        store.state_for(&t.path("link-to-proj")),
        TrustState::Trusted
    );
    assert_eq!(
        store.state_for(&t.path("link-to-proj/sub")),
        TrustState::Trusted
    );
    // A symlink inside a trusted directory that points out of it is not.
    assert_eq!(
        store.state_for(&t.path("work/proj/escape")),
        TrustState::Untrusted
    );
    // `..` cannot climb out of a trusted directory and still look trusted.
    assert_eq!(
        store.state_for(&t.path("work/proj/../other")),
        TrustState::Untrusted
    );
    assert_eq!(
        store.state_for(&t.path("work/proj/sub/..")),
        TrustState::Trusted
    );
    // A directory that does not exist cannot be resolved, so it is untrusted.
    assert_eq!(
        store.state_for(&t.path("work/proj/missing")),
        TrustState::Untrusted
    );
}

#[test]
fn trusting_through_a_symlink_records_the_real_directory() {
    let t = Tree::new();
    symlink(t.path("work/proj"), t.path("link-to-proj")).unwrap();
    let mut store = t.load();
    store.trust_dir(&t.path("link-to-proj")).unwrap();
    assert_eq!(t.file_json()["dirs"], json!([t.path("work/proj")]));

    // Repointing the link later does not carry the trust to the new target.
    fs::remove_file(t.path("link-to-proj")).unwrap();
    symlink(t.path("work/other"), t.path("link-to-proj")).unwrap();
    assert_eq!(
        t.load().state_for(&t.path("link-to-proj")),
        TrustState::Untrusted
    );
}

#[test]
fn a_differently_cased_path_is_trusted_only_if_it_is_the_same_directory() {
    let t = Tree::new();
    fs::create_dir_all(t.path("case/Proj")).unwrap();
    let mut store = t.load();
    store.trust_dir(&t.path("case/Proj")).unwrap();
    let other_case = t.path("case/proj");
    if other_case.exists() {
        // Case-insensitive volume: canonicalizing returns the on-disk case, so the
        // differently-cased path is the same directory and is trusted.
        assert_eq!(store.state_for(&other_case), TrustState::Trusted);
    } else {
        // Case-sensitive volume: `proj` is a different directory and is not trusted.
        fs::create_dir(&other_case).unwrap();
        assert_eq!(store.state_for(&other_case), TrustState::Untrusted);
    }
}

#[test]
fn run_grant_is_not_persisted() {
    let t = Tree::new();
    let d = t.path("work/proj");
    let store = t.load();
    let view = store.with_run_grant(&d);
    assert_eq!(view.state_for(&d), TrustState::Trusted);
    assert_eq!(view.state_for(&d.join("sub")), TrustState::Trusted);
    assert_eq!(view.state_for(&t.path("work/other")), TrustState::Untrusted);
    assert_eq!((view.as_fn())(&d), TrustState::Trusted);
    assert!(
        !t.trust_file().exists(),
        "a run grant must not write trust.json"
    );

    let reloaded = t.load();
    assert_eq!(reloaded.view().state_for(&d), TrustState::Untrusted);
    assert_eq!(reloaded.state_for(&d), TrustState::Untrusted);
}

#[test]
fn view_covers_persisted_dirs_and_the_run_grant() {
    let t = Tree::new();
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();
    let view = store.with_run_grant(&t.path("work/other"));
    assert_eq!(
        view.state_for(&t.path("work/proj/sub")),
        TrustState::Trusted
    );
    assert_eq!(view.state_for(&t.path("work/other")), TrustState::Trusted);
    assert_eq!(
        view.state_for(&t.path("work/project")),
        TrustState::Untrusted
    );
    // The persisted view alone does not include the grant.
    assert_eq!(
        store.view().state_for(&t.path("work/other")),
        TrustState::Untrusted
    );
    assert_eq!(
        (store.view().as_fn())(&t.path("work/proj")),
        TrustState::Trusted
    );
}

#[test]
fn a_run_grant_for_a_missing_dir_grants_nothing() {
    let t = Tree::new();
    let view = t.load().with_run_grant(&t.path("work/missing"));
    assert_eq!(
        view.state_for(&t.path("work/missing")),
        TrustState::Untrusted
    );
    assert_eq!(view.state_for(&t.root), TrustState::Untrusted);
}

#[test]
fn trust_file_is_private() {
    let t = Tree::new();
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();
    assert_eq!(mode(&t.trust_file()), 0o600);
    assert_eq!(mode(&t.fusor), 0o700);
    // Written through a temporary file and a rename, which leaves nothing behind.
    let mut names: Vec<_> = fs::read_dir(&t.fusor)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["trust.json", "trust.lock"]);
    assert_eq!(
        t.file_json(),
        json!({ "dirs": [t.path("work/proj")], "content": {} })
    );
}

#[test]
fn trusting_a_missing_dir_is_an_error_and_writes_nothing() {
    let t = Tree::new();
    let mut store = t.load();
    assert!(store.trust_dir(&t.path("work/missing")).is_err());
    assert!(!t.trust_file().exists());
}

#[test]
fn trust_dir_keeps_entries_another_process_wrote() {
    let t = Tree::new();
    let mut first = t.load();
    let mut second = t.load();
    first.trust_dir(&t.path("work/proj")).unwrap();
    second.trust_dir(&t.path("work/other")).unwrap();
    let reloaded = t.load();
    assert_eq!(
        reloaded.state_for(&t.path("work/proj")),
        TrustState::Trusted
    );
    assert_eq!(
        reloaded.state_for(&t.path("work/other")),
        TrustState::Trusted
    );
}

#[test]
fn content_hash_trust_round_trips() {
    let t = Tree::new();
    let mut store = t.load();
    assert!(!store.is_content_trusted(ContentKind::Hook, HASH));
    store.trust_content(ContentKind::Hook, HASH).unwrap();
    store.trust_content(ContentKind::McpServer, HASH).unwrap();
    for kind in [ContentKind::Gate, ContentKind::SetupCommand] {
        store.trust_content(kind, HASH).unwrap();
    }

    let reloaded = t.load();
    assert!(reloaded.is_content_trusted(ContentKind::Hook, HASH));
    assert!(reloaded.is_content_trusted(ContentKind::McpServer, HASH));
    assert!(reloaded.is_content_trusted(ContentKind::Gate, HASH));
    assert!(reloaded.is_content_trusted(ContentKind::SetupCommand, HASH));
    // Trust for one kind does not carry to another.
    assert!(!reloaded.is_content_trusted(ContentKind::Profile, HASH));
    assert!(!reloaded.is_content_trusted(ContentKind::SkillCommand, HASH));
    assert!(!reloaded.is_content_trusted(ContentKind::Hook, &"0".repeat(64)));
    assert_eq!(
        t.file_json()["content"],
        json!({
            "hook": [HASH],
            "mcp_server": [HASH],
            "gate": [HASH],
            "setup_command": [HASH],
        })
    );
    // Content trust trusts no directory.
    assert!(t.file_json()["dirs"].as_array().unwrap().is_empty());
}

#[test]
fn content_hashes_must_be_lowercase_sha256_hex() {
    let t = Tree::new();
    let mut store = t.load();
    for bad in [
        "",
        "abc",
        &HASH.to_uppercase(),
        &format!("{HASH}0"),
        &"g".repeat(64),
    ] {
        assert!(
            matches!(
                store.trust_content(ContentKind::Hook, bad),
                Err(TrustError::InvalidHash(_))
            ),
            "{bad:?} was accepted"
        );
    }
    assert!(!t.trust_file().exists());
}

#[test]
fn a_corrupt_trust_file_trusts_nothing_and_is_reported() {
    let cases = [
        "not json",
        "[]",
        r#"{"dirs": "/"}"#,
        r#"{"dirs": [1]}"#,
        r#"{"dirs": ["relative/dir"]}"#,
        r#"{"dirs": ["/a/../b"]}"#,
        r#"{"content": {"hook": "x"}}"#,
        r#"{"content": {"hook": ["not-a-hash"]}}"#,
    ];
    for body in cases {
        let t = Tree::new();
        t.write_trust_file(body);
        let err = TrustStore::load(&t.fusor, &t.home).err();
        assert!(
            matches!(err, Some(TrustError::Corrupt { .. })),
            "{body:?} gave {err:?}"
        );
        // The bad file is left for the user to inspect.
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), body);
    }
}

#[test]
fn an_unreadable_trust_file_is_an_error() {
    let t = Tree::new();
    // A directory where the file should be cannot be read as one. Both modes are set so
    // the umask cannot turn this into an `Insecure` refusal instead.
    fs::create_dir_all(t.trust_file()).unwrap();
    for d in [&t.fusor, &t.trust_file()] {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(matches!(
        TrustStore::load(&t.fusor, &t.home),
        Err(TrustError::Io { .. })
    ));
}

#[test]
fn a_trust_file_others_can_write_is_refused() {
    let t = Tree::new();
    t.write_trust_file(&json!({ "dirs": [t.path("work/proj")] }).to_string());
    for m in [0o620, 0o602, 0o666] {
        fs::set_permissions(t.trust_file(), fs::Permissions::from_mode(m)).unwrap();
        assert!(
            matches!(
                TrustStore::load(&t.fusor, &t.home),
                Err(TrustError::Insecure { .. })
            ),
            "mode {m:o} was accepted"
        );
    }
    fs::set_permissions(t.trust_file(), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        t.load().state_for(&t.path("work/proj")),
        TrustState::Trusted
    );
}

#[test]
fn unknown_content_kinds_survive_a_rewrite() {
    let t = Tree::new();
    t.write_trust_file(&json!({ "dirs": [], "content": { "future_kind": [HASH] } }).to_string());
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();
    assert_eq!(t.file_json()["content"], json!({ "future_kind": [HASH] }));
}

#[test]
fn a_fusor_home_others_can_write_is_refused() {
    let t = Tree::new();
    t.write_trust_file(&json!({ "dirs": [t.path("work/proj")] }).to_string());
    for m in [0o770, 0o707, 0o777] {
        fs::set_permissions(&t.fusor, fs::Permissions::from_mode(m)).unwrap();
        assert!(
            matches!(
                TrustStore::load(&t.fusor, &t.home),
                Err(TrustError::Insecure { .. })
            ),
            "home mode {m:o} was accepted"
        );
    }
    fs::set_permissions(&t.fusor, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        t.load().state_for(&t.path("work/proj")),
        TrustState::Trusted
    );
}

#[test]
fn trusting_root_home_or_an_ancestor_of_home_is_refused() {
    let t = Tree::new();
    fs::create_dir_all(t.home.join("code/repo")).unwrap();
    symlink(&t.home, t.path("home-link")).unwrap();
    let mut store = t.load();
    for dir in [
        PathBuf::from("/"),
        t.home.clone(),
        t.root.clone(),
        t.path("home-link"),
        t.home.join("code/.."),
    ] {
        assert!(
            matches!(store.trust_dir(&dir), Err(TrustError::TooBroad { .. })),
            "{} was accepted",
            dir.display()
        );
    }
    assert!(!t.trust_file().exists());
    assert_eq!(store.state_for(&t.home), TrustState::Untrusted);

    // A directory under home is still accepted.
    store.trust_dir(&t.home.join("code/repo")).unwrap();
    assert_eq!(
        store.state_for(&t.home.join("code/repo")),
        TrustState::Trusted
    );
    assert_eq!(store.state_for(&t.home.join("code")), TrustState::Untrusted);
}

#[test]
fn run_grant_only_works_without_reading_a_broken_trust_file() {
    let t = Tree::new();
    t.write_trust_file("not json");
    assert!(TrustStore::load(&t.fusor, &t.home).is_err());
    let view = TrustView::run_grant_only(&t.path("work/proj"));
    assert_eq!(view.state_for(&t.path("work/proj")), TrustState::Trusted);
    assert_eq!(
        view.state_for(&t.path("work/proj/sub/deep")),
        TrustState::Trusted
    );
    assert_eq!(
        view.state_for(&t.path("work/project")),
        TrustState::Untrusted
    );
    assert_eq!(view.state_for(&t.path("work")), TrustState::Untrusted);
    assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), "not json");
    let missing = TrustView::run_grant_only(&t.path("work/missing"));
    assert_eq!(missing.state_for(&t.root), TrustState::Untrusted);
}

#[test]
fn a_failed_directory_sync_after_the_rename_still_persists() {
    let t = Tree::new();
    fs::create_dir_all(&t.fusor).unwrap();
    // Write and search but no read: the temp file and the rename succeed, while opening
    // the directory to sync it fails (except as root, where it succeeds anyway).
    fs::set_permissions(&t.fusor, fs::Permissions::from_mode(0o300)).unwrap();
    let mut store = t.load();
    let result = store.trust_dir(&t.path("work/proj"));
    fs::set_permissions(&t.fusor, fs::Permissions::from_mode(0o700)).unwrap();
    result.unwrap();
    assert_eq!(store.state_for(&t.path("work/proj")), TrustState::Trusted);
    assert_eq!(
        t.load().state_for(&t.path("work/proj")),
        TrustState::Trusted
    );
}

#[test]
fn a_stored_entry_for_root_home_or_above_home_fails_to_load() {
    let t = Tree::new();
    fs::create_dir_all(t.home.join("code/repo")).unwrap();
    for dir in [PathBuf::from("/"), t.home.clone(), t.root.clone()] {
        let body = json!({ "dirs": [t.path("work/proj"), dir] }).to_string();
        t.write_trust_file(&body);
        let err = TrustStore::load(&t.fusor, &t.home).err();
        assert!(
            matches!(err, Some(TrustError::Corrupt { .. })),
            "{} gave {err:?}",
            dir.display()
        );
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), body);
        // `--trust` still works with the file refused.
        let view = TrustView::run_grant_only(&t.path("work/other"));
        assert_eq!(view.state_for(&t.path("work/other")), TrustState::Trusted);
    }
    t.write_trust_file(&json!({ "dirs": [t.home.join("code/repo")] }).to_string());
    let store = t.load();
    assert_eq!(
        store.state_for(&t.home.join("code/repo")),
        TrustState::Trusted
    );
    assert_eq!(store.state_for(&t.home), TrustState::Untrusted);
}

#[test]
fn too_broad_is_the_root_the_home_and_its_ancestors() {
    let home = Path::new("/home/me");
    assert!(too_broad(Path::new("/"), home));
    assert!(too_broad(Path::new("/home"), home));
    assert!(too_broad(home, home));
    assert!(!too_broad(Path::new("/home/me/src"), home));
    assert!(!too_broad(Path::new("/home/other"), home));
}

#[test]
fn a_missing_file_in_a_writable_home_trusts_nothing_and_writes_are_refused() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    t.write_trust_file("{}");
    fs::remove_file(t.trust_file()).unwrap();
    for m in [0o775, 0o707] {
        fs::set_permissions(&t.fusor, fs::Permissions::from_mode(m)).unwrap();
        let mut store = t.load();
        assert_eq!(store.state_for(&dir), TrustState::Untrusted);
        for result in [
            store.trust_dir(&dir),
            store.trust_content(ContentKind::Hook, HASH),
            store.remember(&dir, &BTreeSet::new()),
            store.forget(&dir).map(|_| ()),
            store.narrow(&dir, &BTreeSet::new()),
        ] {
            assert!(matches!(result, Err(TrustError::Insecure { path, .. }) if path == t.fusor));
        }
        assert!(!t.trust_file().exists());
        assert!(!t.fusor.join("trust.lock").exists());
    }
}

#[test]
fn a_content_write_starts_from_disk_even_if_the_file_was_removed() {
    let t = Tree::new();
    let mut store = t.load();
    store.trust_dir(&t.path("work/proj")).unwrap();
    store.trust_content(ContentKind::Hook, HASH).unwrap();
    fs::remove_file(t.trust_file()).unwrap();
    store.trust_content(ContentKind::Gate, HASH).unwrap();
    for s in [store, t.load()] {
        assert_eq!(s.state_for(&t.path("work/proj")), TrustState::Untrusted);
        assert!(!s.is_content_trusted(ContentKind::Hook, HASH));
        assert!(s.is_content_trusted(ContentKind::Gate, HASH));
    }
}

#[test]
fn writers_that_finish_together_all_land() {
    for _ in 0..20 {
        let t = Tree::new();
        let start = std::sync::Barrier::new(8);
        let dirs: Vec<_> = (0..8).map(|i| t.path(&format!("work/{i}"))).collect();
        std::thread::scope(|scope| {
            for dir in &dirs {
                fs::create_dir(dir).unwrap();
                let mut store = t.load();
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    store.trust_dir(dir).unwrap();
                });
            }
        });
        let store = t.load();
        for dir in dirs {
            assert_eq!(store.state_for(&dir), TrustState::Trusted);
        }
    }
}

#[test]
fn the_lock_file_is_private_and_empty() {
    let t = Tree::new();
    t.load().trust_dir(&t.path("work/proj")).unwrap();
    let lock = t.fusor.join("trust.lock");
    assert_eq!(mode(&lock), 0o600);
    assert_eq!(fs::read(lock).unwrap(), b"");
}

#[test]
fn a_bad_folders_key_or_a_record_without_well_formed_rules_makes_the_file_corrupt() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let valid = json!({"rules":[]});
    let mut cases = vec![
        json!([]),
        json!({"relative":valid}),
        json!({"/a/../b":valid}),
        json!({(t.home.to_str().unwrap()):valid}),
    ];
    for record in [
        json!({}),
        json!({"rules":"none"}),
        json!({"rules":[["allow"]]}),
        json!({"rules":[["allow", 1]]}),
        json!({"rules":[["allow", "Bash", "extra"]]}),
        json!({"rules":[["other","Bash"]]}),
        json!({"rules":[["mode","default"]]}),
        json!({"rules":[["mode","unknown"]]}),
        json!({"rules":[["mode","plan"],["mode","dontAsk"]]}),
    ] {
        cases.push(json!({(dir.to_str().unwrap()):record}));
    }
    let mut store = t.load();
    for folders in cases {
        let body = json!({"dirs":[dir],"folders":folders}).to_string();
        t.write_trust_file(&body);
        assert!(
            matches!(
                TrustStore::load(&t.fusor, &t.home),
                Err(TrustError::Corrupt { .. })
            ),
            "{body}"
        );
        assert!(matches!(
            store.trust_dir(&dir),
            Err(TrustError::Corrupt { .. })
        ));
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), body);
        assert_eq!(store.state_for(&dir), TrustState::Untrusted);
    }
}

fn rules(texts: &[&str]) -> BTreeSet<Rule> {
    texts.iter().map(|s| Rule::Allow((*s).into())).collect()
}

#[test]
fn a_file_without_the_folders_key_still_loads() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    t.write_trust_file(&json!({"dirs":[dir],"content":{"hook":[HASH]}}).to_string());
    let store = t.load();
    assert!(store.is_content_trusted(ContentKind::Hook, HASH));
    assert!(store.lookup(&dir).is_tree());
    assert_eq!(store.entries().len(), 1);
}

#[test]
fn a_remembered_folder_is_found_by_its_path() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut store = t.load();
    for accepted in [rules(&["Bash(git status)"]), rules(&[])] {
        store.remember(&dir, &accepted).unwrap();
        for s in [&store, &t.load()] {
            assert_eq!(s.lookup(&dir).rules(), Some(&accepted));
            assert_eq!(s.view().state_for(&dir), TrustState::Untrusted);
            assert_eq!(s.state_for(&dir), TrustState::Untrusted);
        }
    }
}

#[test]
fn a_symlink_to_a_remembered_folder_is_trusted() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let link = t.path("link");
    symlink(&dir, &link).unwrap();
    let accepted = rules(&["Read"]);
    t.load().remember(&link, &accepted).unwrap();
    let store = t.load();
    assert_eq!(store.lookup(&link).rules(), Some(&accepted));
    assert_eq!(store.lookup(&dir).rules(), Some(&accepted));
    fs::rename(&dir, t.path("moved")).unwrap();
    symlink(t.path("work/project"), &dir).unwrap();
    assert!(t.load().lookup(&link).rules().is_none());
}

#[test]
fn a_directory_placed_at_a_remembered_path_is_the_same_folder() {
    let t = Tree::new();
    let dir = t.path("work/other");
    let accepted = rules(&["Edit"]);
    t.load().remember(&dir, &accepted).unwrap();
    fs::rename(t.path("work/project"), &dir).unwrap();
    assert_eq!(t.load().lookup(&dir).rules(), Some(&accepted));
}

#[test]
fn a_nested_directory_below_a_remembered_folder_is_not_covered() {
    let t = Tree::new();
    t.load()
        .remember(&t.path("work/proj"), &rules(&[]))
        .unwrap();
    let below = t.load().lookup(&t.path("work/proj/sub"));
    assert!(!below.is_tree() && below.rules().is_none());
}

#[test]
fn a_dirs_entry_at_or_above_the_folder_wins_over_its_record() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut store = t.load();
    store.remember(&dir, &rules(&["Write"])).unwrap();
    store.trust_dir(&t.path("work")).unwrap();
    assert!(t.load().lookup(&dir).is_tree());
    store.trust_dir(&dir).unwrap();
    store.forget(&t.path("work")).unwrap();
    assert!(t.load().lookup(&dir).is_tree());
    assert_eq!(store.entries().len(), 1);
    assert!(t.file_json()["folders"][dir.to_str().unwrap()].is_object());
}

#[test]
fn the_stored_rules_are_sorted_and_without_duplicates() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut accepted = rules(&["Write", "Bash", "Bash", "Bash\u{200b}", " Bash\n"]);
    accepted.insert(Rule::Mode("dontAsk"));
    t.load().remember(&dir, &accepted).unwrap();
    assert_eq!(
        t.file_json()["folders"][dir.to_str().unwrap()],
        json!({"rules":[
            ["allow"," Bash\n"], ["allow","Bash"], ["allow","Bash\u{200b}"], ["allow","Write"], ["mode","dontAsk"]
        ]})
    );
    assert_eq!(t.load().lookup(&dir).rules(), Some(&accepted));
}

#[test]
fn a_folder_past_the_cap_cannot_be_remembered() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut store = t.load();
    let mut accepted: BTreeSet<_> = (0..199).map(|n| Rule::Allow(format!("{n:03}"))).collect();
    let extra = 16 * 1024 - 199 * 3;
    accepted.insert(Rule::Allow("x".repeat(extra)));
    store.remember(&dir, &accepted).unwrap();
    let before = fs::read(t.trust_file()).unwrap();
    for n in [201, 200] {
        let mut too_many = accepted.clone();
        if n == 200 {
            too_many.pop_last();
            too_many.insert(Rule::Allow("é".repeat(extra / 2 + 1)));
        } else {
            too_many.insert(Rule::Mode("plan"));
        }
        assert!(matches!(
            store.remember(&dir, &too_many),
            Err(TrustError::TooManyRules { count, .. }) if count == n
        ));
        assert_eq!(fs::read(t.trust_file()).unwrap(), before);
        assert_eq!(store.lookup(&dir).rules(), Some(&accepted));
    }
}

#[test]
fn remember_refuses_broad_missing_and_non_directory_paths() {
    let t = Tree::new();
    t.write_trust_file("{}");
    let mut store = t.load();
    for dir in [&t.home, &t.root, &t.path("missing"), &t.trust_file()] {
        assert!(store.remember(dir, &rules(&[])).is_err());
    }
    assert_eq!(t.file_json(), json!({}));
}

#[test]
fn a_folder_forgotten_while_a_question_was_up_stays_forgotten() {
    let t = Tree::new();
    let (x, y, z) = (
        t.path("work/proj"),
        t.path("work/project"),
        t.path("work/other"),
    );
    let mut b = t.load();
    let more = rules(&["Read", "Write"]);
    let fewer = rules(&["Read"]);
    b.remember(&x, &more).unwrap();
    b.remember(&y, &more).unwrap();
    let mut a = t.load();
    b.forget(&x).unwrap();
    b.remember(&y, &fewer).unwrap();
    a.remember(&z, &more).unwrap();
    for s in [a, t.load()] {
        assert!(s.lookup(&x).rules().is_none());
        assert_eq!(s.lookup(&y).rules(), Some(&fewer));
        assert_eq!(s.lookup(&z).rules(), Some(&more));
    }
}

#[test]
fn trust_dir_keeps_the_folders_that_are_on_disk() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut a = t.load();
    let accepted = rules(&["Read"]);
    t.load().remember(&dir, &accepted).unwrap();
    a.trust_dir(&t.path("work/project")).unwrap();
    assert_eq!(t.load().lookup(&dir).rules(), Some(&accepted));
    assert_eq!(a.lookup(&dir).rules(), Some(&accepted));
}

#[test]
fn a_directory_forgotten_by_another_store_is_not_written_back() {
    let t = Tree::new();
    let (x, y) = (t.path("work/proj"), t.path("work/other"));
    t.load().trust_dir(&x).unwrap();
    let mut a = t.load();
    t.load().forget(&x).unwrap();
    a.trust_dir(&y).unwrap();
    for s in [a, t.load()] {
        assert_eq!(s.state_for(&x), TrustState::Untrusted);
        assert_eq!(s.state_for(&y), TrustState::Trusted);
    }
}

#[test]
fn forget_reports_only_what_it_found_under_the_lock() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut a = t.load();
    let mut b = t.load();
    b.trust_dir(&t.path("work")).unwrap();
    b.trust_dir(&dir).unwrap();
    let result = a.forget(&dir).unwrap();
    assert!(result.removed);
    assert_eq!(result.parent, Some(t.path("work")));
    a.forget(&t.path("work")).unwrap();
    let result = b.forget(&dir).unwrap();
    assert!(!result.removed);
    assert_eq!(result.parent, None);
}

#[test]
fn a_write_waits_for_the_lock_and_gives_up_with_nothing_written() {
    use std::time::{Duration, Instant};

    let t = Tree::new();
    let dir = t.path("work/proj");
    let accepted = rules(&["Bash"]);
    t.load().remember(&dir, &accepted).unwrap();
    let before = fs::read(t.trust_file()).unwrap();
    let path = t.fusor.join("trust.lock");
    let lock = fs::File::open(&path).unwrap();
    lock.lock().unwrap();
    let mut store = t.load();
    assert_eq!(store.lookup(&dir).rules(), Some(&accepted));
    let wait = Duration::from_millis(100);
    store.set_lock_wait(wait);
    let start = Instant::now();
    for result in [
        store.remember(&dir, &rules(&[])),
        store.forget(&dir).map(|_| ()),
        store.trust_dir(&dir),
        store.narrow(&dir, &rules(&[])),
        store.trust_content(ContentKind::Hook, HASH),
    ] {
        assert!(
            matches!(result, Err(TrustError::Busy { path: p, waited }) if p == path && waited == wait)
        );
    }
    assert!(start.elapsed() >= wait * 5);
    assert_eq!(fs::read(t.trust_file()).unwrap(), before);
    assert_eq!(store.lookup(&dir).rules(), Some(&accepted));
    lock.unlock().unwrap();
    store.remember(&dir, &accepted).unwrap();
    store.narrow(&dir, &rules(&[])).unwrap();
    assert!(store.forget(&dir).unwrap().removed);
    store.trust_dir(&dir).unwrap();
    store.trust_content(ContentKind::Hook, HASH).unwrap();
}

#[test]
fn narrow_only_takes_rules_away() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut store = t.load();
    let now = rules(&["a", "c"]);
    store.narrow(&dir, &now).unwrap();
    assert!(!t.trust_file().exists());
    store.remember(&dir, &rules(&["a", "b"])).unwrap();
    store.narrow(&dir, &now).unwrap();
    assert_eq!(t.load().lookup(&dir).rules(), Some(&rules(&["a"])));
    t.load().forget(&dir).unwrap();
    let before = fs::read(t.trust_file()).unwrap();
    store.narrow(&dir, &now).unwrap();
    assert_eq!(fs::read(t.trust_file()).unwrap(), before);
    assert!(store.lookup(&dir).rules().is_none());
    assert!(t.load().lookup(&dir).rules().is_none());
}

#[test]
fn a_trust_file_that_is_a_pipe_is_an_error_and_is_never_waited_on() {
    use std::time::Duration;

    let t = Tree::new();
    t.write_trust_file("{}");
    fs::remove_file(t.trust_file()).unwrap();
    let made = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(t.trust_file())
        .status()
        .unwrap();
    assert!(made.success());
    let (tx, rx) = std::sync::mpsc::channel();
    let (fusor, home) = (t.fusor.clone(), t.home.clone());
    std::thread::spawn(move || tx.send(TrustStore::load(&fusor, &home).err()));
    let loaded = rx.recv_timeout(Duration::from_secs(10));
    if loaded.is_err() {
        // Let the reader go, so a regression fails here and does not hang the run.
        let _ = fs::OpenOptions::new().write(true).open(t.trust_file());
    }
    let err = loaded.expect("opening a pipe must not wait for a writer");
    // Not `Corrupt`: a pipe with no writer reads as empty, and it is never read.
    assert!(matches!(err, Some(TrustError::Io { .. })), "{err:?}");
    let mut store = TrustStore::load(&t.fusor, &t.home);
    assert!(store.is_err());
    fs::remove_file(t.trust_file()).unwrap();
    store = TrustStore::load(&t.fusor, &t.home);
    assert!(store.is_ok());
}

#[test]
fn a_record_past_the_cap_makes_the_file_corrupt() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let name = dir.to_str().unwrap();
    let many: Vec<_> = (0..201)
        .map(|n| json!(["allow", format!("{n:03}")]))
        .collect();
    let long = vec![json!(["allow", "x".repeat(16 * 1024 + 1)])];
    for rules in [many, long] {
        // One rule fewer, or one byte fewer, loads.
        let mut fits = rules.clone();
        if fits.len() > 1 {
            fits.pop();
        } else {
            fits = vec![json!(["allow", "x".repeat(16 * 1024)])];
        }
        t.write_trust_file(&json!({"folders":{name:{"rules":fits}}}).to_string());
        assert!(t.load().lookup(&dir).rules().is_some());
        let body = json!({"dirs":[dir],"folders":{name:{"rules":rules}}}).to_string();
        t.write_trust_file(&body);
        let err = TrustStore::load(&t.fusor, &t.home).err();
        assert!(matches!(err, Some(TrustError::Corrupt { .. })), "{err:?}");
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), body);
    }
}

#[test]
fn a_lock_file_that_is_a_link_is_not_followed() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    t.write_trust_file("{}");
    let lock = t.fusor.join("trust.lock");
    // A link to nothing: following it would make the file it names.
    let missing = t.path("work/made-through-the-link");
    let there = t.path("work/there");
    fs::write(&there, "kept").unwrap();
    fs::set_permissions(&there, fs::Permissions::from_mode(0o600)).unwrap();
    for target in [&missing, &there] {
        symlink(target, &lock).unwrap();
        let mut store = t.load();
        for result in [
            store.trust_dir(&dir),
            store.remember(&dir, &rules(&[])),
            store.forget(&dir).map(|_| ()),
        ] {
            assert!(
                matches!(&result, Err(TrustError::Io { path, .. }) if *path == lock),
                "{result:?}"
            );
        }
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), "{}");
        fs::remove_file(&lock).unwrap();
    }
    assert!(!missing.exists());
    assert_eq!(fs::read_to_string(&there).unwrap(), "kept");
}

#[test]
fn a_lock_file_others_can_read_or_write_is_refused_with_its_fix() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    t.write_trust_file("{}");
    let lock = t.fusor.join("trust.lock");
    fs::write(&lock, "").unwrap();
    let mut store = t.load();
    for m in [0o644, 0o640, 0o604, 0o660, 0o606, 0o610] {
        fs::set_permissions(&lock, fs::Permissions::from_mode(m)).unwrap();
        for result in [
            store.trust_dir(&dir),
            store.trust_content(ContentKind::Hook, HASH),
            store.remember(&dir, &rules(&[])),
            store.forget(&dir).map(|_| ()),
            store.narrow(&dir, &rules(&[])),
        ] {
            let err = result.expect_err("a lock others can open was used");
            assert!(
                matches!(&err, TrustError::InsecureLock { path, .. } if *path == lock),
                "mode {m:o}: {err:?}"
            );
            let text = err.to_string();
            assert_eq!(text.lines().count(), 1, "{text}");
            for part in [
                format!("{} has mode {m:o}", lock.display()),
                "nothing was written".to_owned(),
                format!("chmod 600 {}", lock.display()),
            ] {
                assert!(text.contains(&part), "{text}");
            }
        }
        assert_eq!(fs::read_to_string(t.trust_file()).unwrap(), "{}");
        assert_eq!(mode(&lock), m, "the lock's mode is the person's to change");
    }
    for m in [0o600, 0o700] {
        fs::set_permissions(&lock, fs::Permissions::from_mode(m)).unwrap();
        store.trust_dir(&dir).unwrap();
    }
}

#[test]
fn a_busy_lock_names_a_next_step() {
    let t = Tree::new();
    t.load().trust_dir(&t.path("work/proj")).unwrap();
    let path = t.fusor.join("trust.lock");
    let lock = fs::File::open(&path).unwrap();
    lock.lock().unwrap();
    let mut store = t.load();
    store.set_lock_wait(std::time::Duration::from_millis(50));
    let text = store
        .trust_dir(&t.path("work/other"))
        .unwrap_err()
        .to_string();
    assert_eq!(
        text,
        format!(
            "waited 0.05 seconds for the lock on {p}: another fusor may be writing, so try \
             again; if none is running, remove {p}",
            p = path.display()
        )
    );
}

#[test]
fn a_folder_recorded_twice_makes_the_file_corrupt() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let name = dir.to_str().unwrap();
    let other = t.path("work/other");
    let one = json!({"rules":[["allow","Bash"]]});
    let two = json!({"rules":[]});
    // The same folder under two spellings that are one path.
    for second in [
        format!("{name}/"),
        format!("{name}//"),
        name.replace("/work/", "/work//"),
        name.replace("/work/", "/work/./"),
    ] {
        let body = json!({"dirs":[other],"folders":{name:one,(second.as_str()):two}}).to_string();
        t.write_trust_file(&body);
        let err = TrustStore::load(&t.fusor, &t.home).err();
        assert!(
            matches!(&err, Some(TrustError::Corrupt { reason, .. }) if reason.contains("twice")),
            "{second}: {err:?}"
        );
        assert!(t.load_err_keeps(&body));
    }
    // One spelling alone still loads, whichever it is.
    t.write_trust_file(&json!({"folders":{(format!("{name}/")):one}}).to_string());
    assert!(t.load().lookup(&dir).rules().is_some());
}

#[test]
fn a_resolved_path_is_recorded_as_given_and_one_that_now_leads_elsewhere_is_refused() {
    let t = Tree::new();
    let (dir, other, link) = (
        t.path("work/proj"),
        t.path("work/other"),
        t.path("work/link"),
    );
    let mut store = t.load();
    store.remember_resolved(&dir, &rules(&["Read"])).unwrap();
    assert_eq!(
        t.file_json()["folders"][dir.to_str().unwrap()]["rules"],
        json!([["allow", "Read"]])
    );
    let before = fs::read(t.trust_file()).unwrap();

    // The path a question drew is swapped for a link to another folder: nothing is
    // recorded, neither for the path nor for where it leads now.
    symlink(&other, &link).unwrap();
    for path in &[link.clone(), t.path("work/proj/../other")] {
        let err = store
            .remember_resolved(path, &rules(&["Bash"]))
            .unwrap_err();
        assert!(
            matches!(&err, TrustError::Moved { dir } if dir == path),
            "{err}"
        );
        assert!(matches!(
            store.replace_resolved(path, &rules(&["Bash"])),
            Err(TrustError::Moved { .. })
        ));
    }
    assert_eq!(fs::read(t.trust_file()).unwrap(), before);
    assert!(t.load().lookup(&other).rules().is_none());
    // The checks `remember` makes still hold for a path that is its own resolution.
    for dir in [&t.home, &t.root, &t.path("missing"), &t.trust_file()] {
        assert!(store.remember_resolved(dir, &rules(&[])).is_err());
    }
    assert_eq!(fs::read(t.trust_file()).unwrap(), before);
}

#[test]
fn replacing_a_record_never_makes_one() {
    let t = Tree::new();
    let dir = t.path("work/proj");
    let mut asking = t.load();
    asking.remember(&dir, &rules(&["Read"])).unwrap();
    assert!(
        asking
            .replace_resolved(&dir, &rules(&["Read", "Bash"]))
            .unwrap()
    );
    assert_eq!(asking.lookup(&dir).rules(), Some(&rules(&["Read", "Bash"])));

    // Another process forgets the folder while this one's question is up.
    assert!(t.load().forget(&dir).unwrap().removed);
    let before = fs::read(t.trust_file()).unwrap();
    assert!(!asking.replace_resolved(&dir, &rules(&["Write"])).unwrap());
    assert_eq!(fs::read(t.trust_file()).unwrap(), before);
    assert!(asking.lookup(&dir).rules().is_none());
    assert!(t.load().lookup(&dir).rules().is_none());
    // A folder never remembered has no record to replace either.
    assert!(
        !asking
            .replace_resolved(&t.path("work/other"), &rules(&[]))
            .unwrap()
    );
    assert!(matches!(
        asking.replace_resolved(
            &dir,
            &(0..201).map(|n| Rule::Allow(n.to_string())).collect()
        ),
        Err(TrustError::TooManyRules { count: 201, .. })
    ));
}

#[test]
fn the_limit_of_a_record_is_said_in_one_place() {
    let allow =
        |n: usize| -> BTreeSet<Rule> { (0..n).map(|i| Rule::Allow(format!("{i:03}"))).collect() };
    // The mode is one of the 200.
    let mut with_mode = allow(199);
    with_mode.insert(Rule::Mode("plan"));
    assert_eq!(record_limit(&allow(200)), None);
    assert_eq!(record_limit(&with_mode), None);
    with_mode.insert(Rule::Allow("one more".into()));
    for over in [allow(201), with_mode] {
        assert_eq!(
            record_limit(&over),
            Some(RecordLimit::Rules {
                count: 201,
                limit: 200
            })
        );
    }
    // Only the text of allow rules counts in bytes.
    for (n, limit) in [
        (16384, None),
        (
            16385,
            Some(RecordLimit::Bytes {
                bytes: 16385,
                limit: 16384,
            }),
        ),
    ] {
        let rules = BTreeSet::from([Rule::Allow("x".repeat(n)), Rule::Mode("acceptEdits")]);
        assert_eq!(record_limit(&rules), limit);
    }
    // What the store refuses is what the function says does not fit.
    let t = Tree::new();
    let mut store = t.load();
    let dir = t.path("work/proj");
    for (rules, fits) in [(allow(200), true), (allow(201), false)] {
        assert_eq!(record_limit(&rules).is_none(), fits);
        assert_eq!(store.remember(&dir, &rules).is_ok(), fits);
    }
}

#[test]
fn a_grant_for_a_resolved_path_is_as_given_and_follows_no_link() {
    let t = Tree::new();
    let (dir, other) = (t.path("work/proj"), t.path("work/other"));
    let view = TrustView::resolved_grant(&dir);
    assert_eq!(view, TrustView::run_grant_only(&dir));
    assert_eq!(view.state_for(&dir), TrustState::Trusted);
    assert_eq!(
        view.state_for(&t.path("work/proj/sub")),
        TrustState::Trusted
    );
    assert_eq!(view.state_for(&other), TrustState::Untrusted);
    // A link given as the path grants nothing where it leads: only a query is resolved.
    let link = t.path("work/link");
    symlink(&other, &link).unwrap();
    let through = TrustView::resolved_grant(&link);
    assert_eq!(through.state_for(&other), TrustState::Untrusted);
    assert_eq!(through.state_for(&link), TrustState::Untrusted);
    assert_eq!(
        TrustView::run_grant_only(&link).state_for(&other),
        TrustState::Trusted
    );
}
