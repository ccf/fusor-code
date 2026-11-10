//! The trust store: directory trust with the descendant rule, run grants, the file's
//! format and permissions, and failing closed on a bad file.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use fusor_config::{ContentKind, TrustError, TrustState, TrustStore, TrustView, too_broad};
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
    let names: Vec<_> = fs::read_dir(&t.fusor)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["trust.json"]);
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
