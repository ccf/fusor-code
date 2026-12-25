use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use fusor_protocol::ParentRef;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{
    AgentRole, CacheIntent, CacheTier, Effort, LogEvent, ModelRef, ProviderId, SessionMeta,
    SessionOutcome, Timestamp,
};
use fusor_store::{SessionId, SessionStore, StoreError};

fn meta(created_at: Timestamp) -> SessionMeta {
    SessionMeta {
        created_at,
        cwd: "/work".into(),
        project_root: "/work".into(),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        },
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: AgentRole::Lead,
        approve_exec_config: false,
    }
}

fn child_meta(created_at: Timestamp, parent: &SessionId) -> SessionMeta {
    SessionMeta {
        parent: Some(ParentRef {
            session: parent.to_string(),
            task: "t1".parse().unwrap(),
            attempt: 1,
        }),
        role: AgentRole::Sidekick,
        ..meta(created_at)
    }
}

fn msg(text: &str) -> JournalEntry {
    JournalEntry::HumanMessage { text: text.into() }
}

fn session_file(root: &Path, id: &SessionId, name: &str) -> std::path::PathBuf {
    root.join("sessions").join(id.to_string()).join(name)
}

#[test]
fn journal_round_trips_in_order_with_its_own_seq() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    // The log has its own sequence: a log record first must not shift the journal's seqs.
    store
        .append(
            &lock,
            &LogEvent::SessionEnded {
                outcome: SessionOutcome::Completed,
            },
        )
        .unwrap();
    let log_before = fs::read(session_file(tmp.path(), &id, "log.jsonl")).unwrap();

    let entries = [msg("one"), msg("two"), msg("three")];
    let seqs: Vec<u64> = entries
        .iter()
        .map(|e| store.journal_append(&lock, e).unwrap())
        .collect();
    assert_eq!(seqs, vec![0, 1, 2]);

    let records = store.read_journal(&id).unwrap();
    assert_eq!(records.len(), 3);
    for (i, (rec, e)) in records.iter().zip(&entries).enumerate() {
        assert_eq!(rec.seq, i as u64);
        assert_eq!(rec.schema, 2);
        assert_eq!(&rec.entry, e);
    }
    assert_eq!(
        fs::read(session_file(tmp.path(), &id, "log.jsonl")).unwrap(),
        log_before
    );
    assert_eq!(store.read_log(&id).unwrap().len(), 1);

    // Each line is a `{seq, ts, schema, entry}` record.
    let text = fs::read_to_string(session_file(tmp.path(), &id, "journal.jsonl")).unwrap();
    let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    let keys: Vec<&str> = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys.len(), 4);
    for k in ["seq", "ts", "schema", "entry"] {
        assert!(keys.contains(&k), "{k} missing from {first}");
    }

    // A restarted process reads the same journal and continues its sequence.
    let reopened = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(reopened.read_journal(&id).unwrap(), records);
    assert_eq!(reopened.journal_append(&lock, &msg("four")).unwrap(), 3);
}

#[test]
fn journal_of_a_session_without_one_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, _lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    assert!(store.read_journal(&id).unwrap().is_empty());
}

#[test]
fn journal_torn_tail_is_dropped_and_truncated() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store.journal_append(&lock, &msg("a")).unwrap();
    store.journal_append(&lock, &msg("b")).unwrap();
    let path = session_file(tmp.path(), &id, "journal.jsonl");

    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(b"{\"seq\":2,\"en").unwrap();
    drop(f);
    assert_eq!(store.read_journal(&id).unwrap().len(), 2);
    // The same store notices the torn tail rather than gluing onto it.
    assert_eq!(store.journal_append(&lock, &msg("c")).unwrap(), 2);
    let records = store.read_journal(&id).unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[2].entry, msg("c"));

    // A restarted process recovers the same way, and a tail longer than the next record is
    // cut off rather than overwritten.
    let long_tail = [b"{\"seq\":3,\"en".as_slice(), &[b'x'; 4096]].concat();
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(&long_tail).unwrap();
    drop(f);
    let reopened = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(reopened.read_journal(&id).unwrap().len(), 3);
    assert_eq!(reopened.journal_append(&lock, &msg("d")).unwrap(), 3);
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains("xxx"));
    assert!(text.ends_with('\n'));
    assert_eq!(text.lines().count(), 4);
    for line in text.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
}

#[test]
fn journal_committed_newer_schema_line_is_refused_not_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store.journal_append(&lock, &msg("a")).unwrap();
    let path = session_file(tmp.path(), &id, "journal.jsonl");
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(
        br#"{"seq":1,"ts":"2026-11-12T00:00:00Z","schema":11,"entry":{"type":"future_thing"}}"#,
    )
    .unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        store.read_journal(&id),
        Err(StoreError::NewerSchema {
            found: 11,
            supported: 10
        })
    ));
    assert!(matches!(
        store.journal_append(&lock, &msg("b")),
        Err(StoreError::NewerSchema { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn journal_record_with_unknown_fields_still_reads() {
    // A newer binary may add fields to a record of this schema; an older one keeps reading.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let path = session_file(tmp.path(), &id, "journal.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"seq":0,"ts":"2026-11-12T00:00:00Z","schema":2,"extra":1,"#,
            r#""entry":{"type":"human_message","text":"hi","later":true}}"#,
            "\n"
        ),
    )
    .unwrap();
    let records = store.read_journal(&id).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].entry, msg("hi"));
    assert_eq!(store.journal_append(&lock, &msg("next")).unwrap(), 1);
}

#[test]
fn v1_store_migrates_to_v10() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("store.json"), br#"{"schema":1}"#).unwrap();
    SessionStore::open(tmp.path()).unwrap();
    let store_json: serde_json::Value =
        serde_json::from_slice(&fs::read(tmp.path().join("store.json")).unwrap()).unwrap();
    assert_eq!(store_json, serde_json::json!({ "schema": 10 }));
}

#[test]
fn new_store_writes_v10_without_migrating() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("home");
    SessionStore::open(&root).unwrap();
    let store_json: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("store.json")).unwrap()).unwrap();
    assert_eq!(store_json, serde_json::json!({ "schema": 10 }));
    // Opening it again is a no-op.
    SessionStore::open(&root).unwrap();
    assert_eq!(
        fs::read(root.join("store.json")).unwrap(),
        br#"{"schema":10}"#
    );
}

#[test]
fn store_with_schema_0_is_refused_not_migrated() {
    // No store was ever written at schema 0, so the v0 step must never run quietly.
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("store.json"), br#"{"schema":0}"#).unwrap();
    assert!(SessionStore::open(tmp.path()).is_err());
    assert_eq!(
        fs::read(tmp.path().join("store.json")).unwrap(),
        br#"{"schema":0}"#
    );
}

/// The bytes an M0 binary wrote: schema-1 `store.json`, `meta.json` without the M1 fields and
/// schema-1 log records.
fn write_m0_store(root: &Path) -> SessionId {
    let id: SessionId = "019a7a3c-1f00-7000-8000-0123456789ab".parse().unwrap();
    let dir = root.join("sessions").join(id.to_string());
    fs::create_dir_all(dir.join("blobs")).unwrap();
    fs::create_dir_all(dir.join("spill")).unwrap();
    fs::write(root.join("store.json"), br#"{"schema":1}"#).unwrap();
    fs::write(
        dir.join("meta.json"),
        r#"{
  "created_at": "2026-11-01T10:00:00Z",
  "cwd": "/work",
  "project_root": "/work",
  "model": { "provider": "anthropic", "model": "claude-opus-5-5" },
  "effort": "medium",
  "cache_ttl": "1h",
  "unattended": true,
  "fusor_version": "0.0.1"
}"#,
    )
    .unwrap();
    fs::write(dir.join("live.lock"), b"").unwrap();
    fs::write(
        dir.join("log.jsonl"),
        concat!(
            r#"{"seq":0,"ts":"2026-11-01T10:00:00Z","schema":1,"event":{"type":"session_ended","outcome":"completed"}}"#,
            "\n"
        ),
    )
    .unwrap();
    id
}

#[test]
fn m0_store_stays_readable_after_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let id = write_m0_store(tmp.path());
    let store = SessionStore::open(tmp.path()).unwrap();

    let log = store.read_log(&id).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].schema, 1);
    let list = store.sessions().unwrap();
    assert!(list.unreadable.is_empty());
    let sessions = list.sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].0, id);
    assert_eq!(sessions[0].1.parent, None);
    assert_eq!(sessions[0].1.role, AgentRole::Lead);
    assert_eq!(store.latest_lead().unwrap(), Some(id));
    assert!(store.read_journal(&id).unwrap().is_empty());

    // The session can be locked and written to again; old and new records coexist.
    let lock = store.lock_session(&id).unwrap().expect("lock is free");
    assert_eq!(
        store
            .append(
                &lock,
                &LogEvent::SessionEnded {
                    outcome: SessionOutcome::Interrupted
                }
            )
            .unwrap(),
        1
    );
    assert_eq!(store.journal_append(&lock, &msg("m1")).unwrap(), 0);
    let log = store.read_log(&id).unwrap();
    assert_eq!(log.iter().map(|r| r.schema).collect::<Vec<_>>(), vec![1, 2]);
}

#[test]
fn lock_session_returns_none_while_held_and_some_after_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    assert!(store.lock_session(&id).unwrap().is_none());
    drop(lock);
    let again = store.lock_session(&id).unwrap().expect("lock is free");
    assert_eq!(again.id(), &id);
    assert!(store.lock_session(&id).unwrap().is_none());
    // The relocked session can be written to.
    store.journal_append(&again, &msg("resumed")).unwrap();
}

#[test]
fn lock_session_rechecks_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    drop(lock);
    let dir = tmp.path().join("sessions").join(id.to_string());
    fs::remove_dir_all(&dir).unwrap();
    assert!(matches!(
        store.lock_session(&id),
        Err(StoreError::Corrupt(_))
    ));
    // Nothing was recreated in its place.
    assert!(!dir.exists());
}

#[test]
fn lock_from_another_root_cannot_write() {
    let tmp = tempfile::tempdir().unwrap();
    let a = SessionStore::open(&tmp.path().join("a")).unwrap();
    let b = SessionStore::open(&tmp.path().join("b")).unwrap();
    let (id, lock_a) = a.create_session(&meta(Timestamp::now())).unwrap();
    // The same session id under the other root.
    let src = tmp.path().join("a").join("sessions").join(id.to_string());
    let dst = tmp.path().join("b").join("sessions").join(id.to_string());
    fs::create_dir(&dst).unwrap();
    fs::copy(src.join("meta.json"), dst.join("meta.json")).unwrap();
    fs::create_dir(dst.join("blobs")).unwrap();
    fs::create_dir(dst.join("spill")).unwrap();

    assert!(b.journal_append(&lock_a, &msg("x")).is_err());
    assert!(
        b.append(
            &lock_a,
            &LogEvent::SessionEnded {
                outcome: SessionOutcome::Completed
            }
        )
        .is_err()
    );
    assert!(b.put_blob(&lock_a, b"x").is_err());
    assert!(b.spill_file(&lock_a).is_err());
    assert!(!dst.join("journal.jsonl").exists());
    assert!(!dst.join("log.jsonl").exists());
    assert_eq!(fs::read_dir(dst.join("blobs")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(dst.join("spill")).unwrap().count(), 0);
    // Its own store still accepts it.
    a.journal_append(&lock_a, &msg("x")).unwrap();
}

#[test]
fn gc_keeps_children_of_a_live_parent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let now = Timestamp::now() + time::SignedDuration::days(365);
    let max_age = Duration::from_secs(30 * 24 * 3600);

    // A live lead with an idle child: the child is kept while the lead runs.
    let (lead, lead_lock) = store.create_session(&meta(old)).unwrap();
    let (child, child_lock) = store
        .create_child_session(&lead_lock, &child_meta(old, &lead))
        .unwrap();
    drop(child_lock);

    // An idle lead with a live child: the lead is kept while the child runs.
    let (lead2, lead2_lock) = store.create_session(&meta(old)).unwrap();
    let (child2, child2_lock) = store
        .create_child_session(&lead2_lock, &child_meta(old, &lead2))
        .unwrap();
    drop(lead2_lock);

    // An idle lead with an idle child: both go.
    let (lead3, lead3_lock) = store.create_session(&meta(old)).unwrap();
    let (child3, child3_lock) = store
        .create_child_session(&lead3_lock, &child_meta(old, &lead3))
        .unwrap();
    drop(lead3_lock);
    drop(child3_lock);

    let report = store.gc(max_age, now).unwrap();
    let mut removed = vec![lead3, child3];
    removed.sort();
    assert_eq!(report.removed, removed);
    let mut kept = vec![lead, child, lead2, child2];
    kept.sort();
    assert_eq!(report.kept_live, kept);
    for id in [lead, child, lead2, child2] {
        assert!(tmp.path().join("sessions").join(id.to_string()).exists());
    }

    // Once the lead stops, its idle child goes with it.
    drop(lead_lock);
    drop(child2_lock);
    let report = store.gc(max_age, now).unwrap();
    let mut removed = vec![lead, child, lead2, child2];
    removed.sort();
    assert_eq!(report.removed, removed);
}

#[test]
fn latest_lead_skips_child_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(store.latest_lead().unwrap(), None);
    let (old_lead, _l0) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (lead, _l1) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (c1, _l2) = store
        .create_child_session(&_l1, &child_meta(Timestamp::now(), &lead))
        .unwrap();
    let (c2, _l3) = store
        .create_child_session(&_l1, &child_meta(Timestamp::now(), &lead))
        .unwrap();
    assert_eq!(store.latest_lead().unwrap(), Some(lead));

    let children = store.children(&lead).unwrap();
    assert_eq!(children.ids, vec![c1, c2]);
    assert!(children.unreadable.is_empty());
    assert!(store.children(&old_lead).unwrap().ids.is_empty());
    let ids = session_ids(&store);
    assert_eq!(ids, vec![old_lead, lead, c1, c2]);
}

#[test]
fn sessions_skips_a_directory_without_meta() {
    // A session being created has its directory before its meta.json.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (lead, _l) = store.create_session(&meta(Timestamp::now())).unwrap();
    let half: SessionId = "019a7a3c-1f00-7000-8000-0123456789ab".parse().unwrap();
    fs::create_dir(tmp.path().join("sessions").join(half.to_string())).unwrap();
    let ids = session_ids(&store);
    assert_eq!(ids, vec![lead]);
}

fn session_ids(store: &SessionStore) -> Vec<SessionId> {
    let list = store.sessions().unwrap();
    assert!(list.unreadable.is_empty(), "{:?}", list.unreadable);
    list.sessions.into_iter().map(|s| s.0).collect()
}

fn damage_meta(root: &Path, id: &SessionId) {
    fs::write(session_file(root, id, "meta.json"), b"{").unwrap();
}

#[test]
fn sessions_skips_and_reports_an_unreadable_meta() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (bad, _l0) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (good, _l1) = store.create_session(&meta(Timestamp::now())).unwrap();
    damage_meta(tmp.path(), &bad);
    let list = store.sessions().unwrap();
    assert_eq!(
        list.sessions.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![good]
    );
    assert_eq!(list.unreadable.len(), 1);
    assert_eq!(list.unreadable[0].0, bad.to_string());
    assert!(list.unreadable[0].1.contains("meta.json"));
}

#[test]
fn latest_lead_skips_a_corrupt_older_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (old, _l0) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (lead, _l1) = store.create_session(&meta(Timestamp::now())).unwrap();
    damage_meta(tmp.path(), &old);
    assert_eq!(store.latest_lead().unwrap(), Some(lead));
}

#[test]
fn latest_lead_refuses_when_a_newer_session_is_unreadable() {
    // The unreadable session may be the real latest lead: resuming an older one silently
    // would be worse than failing.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (_lead, _l0) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (newer, _l1) = store.create_session(&meta(Timestamp::now())).unwrap();
    damage_meta(tmp.path(), &newer);
    match store.latest_lead() {
        Err(StoreError::Corrupt(msg)) => assert!(msg.contains(&newer.to_string()), "{msg}"),
        other => panic!("expected Corrupt, got {other:?}"),
    }

    // With no readable lead at all, any unreadable entry may be it.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (only, _l) = store.create_session(&meta(Timestamp::now())).unwrap();
    damage_meta(tmp.path(), &only);
    assert!(matches!(store.latest_lead(), Err(StoreError::Corrupt(_))));
}

#[test]
fn a_stray_file_named_like_a_session_is_unreadable_not_fatal() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let stray: SessionId = "019a7a3c-1f00-7000-8000-0123456789ab".parse().unwrap();
    fs::write(tmp.path().join("sessions").join(stray.to_string()), b"x").unwrap();
    // Older than any session made now, so the lead is still found.
    let (lead, _l) = store.create_session(&meta(Timestamp::now())).unwrap();
    let list = store.sessions().unwrap();
    assert_eq!(
        list.sessions.iter().map(|s| s.0).collect::<Vec<_>>(),
        vec![lead]
    );
    assert_eq!(list.unreadable.len(), 1);
    assert_eq!(list.unreadable[0].0, stray.to_string());
    assert_eq!(store.latest_lead().unwrap(), Some(lead));
}

#[test]
fn children_report_unreadable_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (lead, _l0) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (c1, _l1) = store
        .create_child_session(&_l0, &child_meta(Timestamp::now(), &lead))
        .unwrap();
    let (c2, _l2) = store
        .create_child_session(&_l0, &child_meta(Timestamp::now(), &lead))
        .unwrap();
    damage_meta(tmp.path(), &c2);
    let children = store.children(&lead).unwrap();
    assert_eq!(children.ids, vec![c1]);
    assert_eq!(children.unreadable, vec![c2]);
}

#[test]
fn gc_keeps_and_reports_a_session_whose_meta_is_unreadable() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let now = Timestamp::now() + time::SignedDuration::days(365);
    let (lead, _lead_lock) = store.create_session(&meta(old)).unwrap();
    let (child, child_lock) = store
        .create_child_session(&_lead_lock, &child_meta(old, &lead))
        .unwrap();
    drop(child_lock);
    damage_meta(tmp.path(), &child);

    let report = store.gc(Duration::from_secs(30 * 24 * 3600), now).unwrap();
    assert!(report.removed.is_empty(), "{report:?}");
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, child.to_string());
    assert!(tmp.path().join("sessions").join(child.to_string()).exists());
}

#[test]
fn gc_keeps_every_possible_parent_while_an_unreadable_session_is_live() {
    // A live child whose meta is damaged names no parent gc can see, so no lead may go.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let now = Timestamp::now() + time::SignedDuration::days(365);
    let (lead, lead_lock) = store.create_session(&meta(old)).unwrap();
    let (child, _child_lock) = store
        .create_child_session(&lead_lock, &child_meta(old, &lead))
        .unwrap();
    drop(lead_lock);
    damage_meta(tmp.path(), &child);
    // An unrelated old child with a readable meta still goes: its parent is known.
    let (other_lead, other_lock) = store.create_session(&meta(old)).unwrap();
    let (known_child, known_lock) = store
        .create_child_session(&other_lock, &child_meta(old, &other_lead))
        .unwrap();
    drop(known_lock);

    let report = store.gc(Duration::from_secs(30 * 24 * 3600), now).unwrap();
    assert!(
        tmp.path().join("sessions").join(lead.to_string()).exists(),
        "{report:?}"
    );
    assert!(report.kept_live.contains(&lead));
    assert!(!report.removed.contains(&lead));
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, child.to_string());
    assert!(
        report.errors[0].1.contains("live"),
        "{}",
        report.errors[0].1
    );
    // other_lead is live itself, and its known child is kept with it.
    assert!(report.kept_live.contains(&other_lead));
    assert!(report.kept_live.contains(&known_child));
    drop(other_lock);
}

#[test]
fn create_session_refuses_a_child_meta() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (lead, _lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let before = fs::read_dir(tmp.path().join("sessions")).unwrap().count();
    assert!(
        store
            .create_session(&child_meta(Timestamp::now(), &lead))
            .is_err()
    );
    assert_eq!(
        fs::read_dir(tmp.path().join("sessions")).unwrap().count(),
        before
    );
}

#[test]
fn create_child_session_refuses_a_lock_on_another_session_or_store() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(&tmp.path().join("a")).unwrap();
    let other = SessionStore::open(&tmp.path().join("b")).unwrap();
    let (lead, lead_lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (_, unrelated_lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let count = |root: &Path| fs::read_dir(root.join("sessions")).unwrap().count();
    let before = count(&tmp.path().join("a"));

    // The lock is not the session `meta.parent` names.
    assert!(matches!(
        store.create_child_session(&unrelated_lock, &child_meta(Timestamp::now(), &lead)),
        Err(StoreError::Corrupt(_))
    ));
    // The meta names no parent at all.
    assert!(matches!(
        store.create_child_session(&lead_lock, &meta(Timestamp::now())),
        Err(StoreError::Corrupt(_))
    ));
    // The lock belongs to another store.
    assert!(matches!(
        other.create_child_session(&lead_lock, &child_meta(Timestamp::now(), &lead)),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(count(&tmp.path().join("a")), before);
    assert_eq!(count(&tmp.path().join("b")), 0);
    store
        .create_child_session(&lead_lock, &child_meta(Timestamp::now(), &lead))
        .unwrap();
}

#[test]
fn gc_keeps_possible_parents_when_an_unreadable_sessions_lock_cannot_be_probed() {
    // Neither its parent nor whether it runs can be told: gc keeps.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let now = Timestamp::now() + time::SignedDuration::days(365);
    let (lead, lead_lock) = store.create_session(&meta(old)).unwrap();
    let (child, child_lock) = store
        .create_child_session(&lead_lock, &child_meta(old, &lead))
        .unwrap();
    drop(child_lock);
    drop(lead_lock);
    damage_meta(tmp.path(), &child);
    let lock_file = session_file(tmp.path(), &child, "live.lock");
    fs::set_permissions(&lock_file, fs::Permissions::from_mode(0o000)).unwrap();

    let report = store.gc(Duration::from_secs(30 * 24 * 3600), now);
    fs::set_permissions(&lock_file, fs::Permissions::from_mode(0o600)).unwrap();
    let report = report.unwrap();
    assert!(report.kept_live.contains(&lead), "{report:?}");
    assert!(tmp.path().join("sessions").join(lead.to_string()).exists());
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, child.to_string());
}

#[test]
fn gc_counts_a_fresh_journal_as_activity() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let (id, lock) = store.create_session(&meta(old)).unwrap();
    store.journal_append(&lock, &msg("recent")).unwrap();
    drop(lock);
    let dir = tmp.path().join("sessions").join(id.to_string());
    let old_time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    fs::File::open(&dir)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    // Measured from shortly after the journal write, everything but the journal is old.
    let now = Timestamp::now() + time::SignedDuration::hours(1);
    let report = store.gc(Duration::from_secs(24 * 3600), now).unwrap();
    assert!(report.removed.is_empty(), "{report:?}");
    assert!(dir.exists());

    // Control: once the journal is old too, the session goes.
    fs::File::options()
        .write(true)
        .open(dir.join("journal.jsonl"))
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    fs::File::open(&dir)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let report = store.gc(Duration::from_secs(24 * 3600), now).unwrap();
    assert_eq!(report.removed, vec![id]);
}

#[test]
fn session_tag_is_the_last_12_hex_characters() {
    let id: SessionId = "019a7a3c-1f00-7000-8000-0123456789ab".parse().unwrap();
    assert_eq!(id.tag(), "0123456789ab");
}

#[test]
fn live_lock_unlocks_even_when_its_fd_was_duplicated() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    // A duplicate shares the open file description, and so the flock, as a forked child's
    // inherited descriptor would.
    let dup = unsafe { BorrowedFd::borrow_raw(lock.as_raw_fd()) }
        .try_clone_to_owned()
        .unwrap();
    drop(lock);
    let other = SessionStore::open(tmp.path()).unwrap();
    assert!(other.lock_session(&id).unwrap().is_some());
    drop(dup);
}

#[test]
fn a_missing_or_shortened_journal_cannot_confirm_a_previous_read() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store.journal_append(&lock, &msg("a")).unwrap();
    let (_, at) = store.read_journal_from(&id, 0).unwrap();
    let path = session_file(tmp.path(), &id, "journal.jsonl");
    let saved = path.with_extension("saved");
    fs::rename(&path, &saved).unwrap();
    assert!(store.read_journal_from(&id, at).is_err());
    fs::write(&path, "").unwrap();
    assert!(store.read_journal_from(&id, at).is_err());
    fs::rename(saved, path).unwrap();
    assert_eq!(store.read_journal_from(&id, at).unwrap(), (vec![], at));
}

#[test]
fn journal_cursor_reads_only_new_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    // Nothing journalled yet: nothing, and the cursor stays at the start.
    assert_eq!(store.read_journal_from(&id, 0).unwrap(), (vec![], 0));
    store.journal_append(&lock, &msg("a")).unwrap();
    store.journal_append(&lock, &msg("b")).unwrap();
    let (first, at) = store.read_journal_from(&id, 0).unwrap();
    assert_eq!(
        first.iter().map(|r| r.entry.clone()).collect::<Vec<_>>(),
        [msg("a"), msg("b")]
    );
    let path = session_file(tmp.path(), &id, "journal.jsonl");
    assert_eq!(at, fs::metadata(&path).unwrap().len());
    // Read again from there: nothing new.
    assert_eq!(store.read_journal_from(&id, at).unwrap(), (vec![], at));

    store.journal_append(&lock, &msg("c")).unwrap();
    let (next, at2) = store.read_journal_from(&id, at).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].seq, &next[0].entry), (2, &msg("c")));
    assert!(at2 > at);

    // A torn tail (an append in progress) is not read, and the cursor stays before it.
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(b"{\"seq\":3,\"en").unwrap();
    drop(f);
    assert_eq!(store.read_journal_from(&id, at2).unwrap(), (vec![], at2));
    // The next append replaces it, and the cursor reads that.
    store.journal_append(&lock, &msg("d")).unwrap();
    let (last, _) = store.read_journal_from(&id, at2).unwrap();
    assert_eq!(
        last.iter().map(|r| r.entry.clone()).collect::<Vec<_>>(),
        [msg("d")]
    );
}

#[test]
fn live_and_legacy_claims_and_results_keep_their_minimum_versions() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let init = JournalEntry::ScoutInit {
        identity: None,
        branch: None,
        root: "/work".into(),
        policy_hashes: Default::default(),
    };
    store.journal_append(&lock, &init).unwrap();
    let plan = serde_json::json!({"step":"s1","version":1});
    for sha in [Some("a".repeat(40)), None] {
        let claim = serde_json::json!({
            "type":"task_claimed","task":"t1",
            "envelope":{"task_id":"t1","base_sha":sha,"plan_ref":plan},
            "brief":{"kind":"query","goal":"read","files":[],"constraints":[],"acceptance":[],
                "may_edit_tests":false,"capabilities":{},"budget":{"usd_cents":2,"wall_clock_s":1}}
        });
        let result = serde_json::json!({
            "type":"task_result","task":"t1","result":{"task_id":"t1","base_sha":sha,
                "head_sha":null,"plan_ref":plan,"status":"done","checks":{},"flags":[],
                "review":{"diffstat":[],"hunks":[],"omitted":[],"full":true,"sampled":false,"logs":{}},
                "report":{"claimed_status":"done","findings":[],"open_questions":[],"notes":""}}
        });
        for raw in [claim, result] {
            let entry = serde_json::from_value(raw).unwrap();
            store.journal_append(&lock, &entry).unwrap();
        }
    }
    let records = store.read_journal(&id).unwrap();
    assert_eq!(
        records.iter().map(|r| r.schema).collect::<Vec<_>>(),
        [5, 2, 2, 5, 5]
    );
}

#[test]
fn a_folder_identity_requires_the_new_reader() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let entry = serde_json::from_value(serde_json::json!({
        "type":"scout_init", "root":"/work", "policy_hashes":{},
        "identity":"2:3", "branch":{"folder":{"identity":"2:3","unborn":null}}
    }))
    .unwrap();
    store.journal_append(&lock, &entry).unwrap();
    let records = store.read_journal(&id).unwrap();
    assert_eq!(records[0].schema, 6);
    assert_eq!(records[0].entry, entry);
}

#[test]
fn a_claim_that_names_skills_needs_a_newer_reader() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    for skills in [None, Some(serde_json::json!(["check-links"]))] {
        let mut raw = serde_json::json!({
            "type":"task_claimed","task":"t1",
            "envelope":{"task_id":"t1","base_sha":"a".repeat(40),"plan_ref":{"step":"s1","version":1}},
            "brief":{"kind":"query","goal":"read","files":[],"constraints":[],"acceptance":[],
                "may_edit_tests":false,"capabilities":{},"budget":{"usd_cents":2,"wall_clock_s":1}}
        });
        if let Some(skills) = skills {
            raw["brief"]["skills"] = skills;
        }
        let entry = serde_json::from_value(raw).unwrap();
        store.journal_append(&lock, &entry).unwrap();
    }
    let records = store.read_journal(&id).unwrap();
    assert_eq!(records.iter().map(|r| r.schema).collect::<Vec<_>>(), [2, 9]);
}

#[test]
fn a_claim_with_a_role_needs_a_newer_reader() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::open(dir.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let role =
        serde_json::json!({"name":"docs","source":"/work/.claude/agents/docs.md","version":"v1"});
    // The role decides, whatever else the brief asks for.
    for (role, skills) in [
        (None, serde_json::json!([])),
        (None, serde_json::json!(["check-links"])),
        (Some(&role), serde_json::json!([])),
        (Some(&role), serde_json::json!(["check-links"])),
    ] {
        let mut raw = serde_json::json!({
            "type":"task_claimed","task":"t1",
            "envelope":{"task_id":"t1","base_sha":"a".repeat(40),"plan_ref":{"step":"s1","version":1}},
            "brief":{"kind":"query","goal":"read","files":[],"constraints":[],"acceptance":[],
                "may_edit_tests":false,"capabilities":{},"budget":{"usd_cents":2,"wall_clock_s":1},
                "skills":skills}
        });
        if let Some(role) = role {
            raw["role"] = role.clone();
        }
        let entry = serde_json::from_value(raw).unwrap();
        store.journal_append(&lock, &entry).unwrap();
    }
    let records = store.read_journal(&id).unwrap();
    let schemas: Vec<_> = records.iter().map(|r| r.schema).collect();
    assert_eq!(schemas, [2, 9, 10, 10]);
}
