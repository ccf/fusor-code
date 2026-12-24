use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use fusor_protocol::{
    CacheIntent, CacheTier, Effort, LogEvent, ModelRef, ProviderId, SessionMeta, SessionOutcome,
    Timestamp,
};
use fusor_store::{LiveLock, Migration, SCHEMA_VERSION, SessionStore, StoreError, migrate};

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
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    }
}

fn ended(outcome: SessionOutcome) -> LogEvent {
    LogEvent::SessionEnded { outcome }
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn open_creates_private_dirs_and_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("home");
    let store = SessionStore::open(&root).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let blob = store.put_blob(&lock, b"hello").unwrap();

    let sdir = root.join("sessions").join(id.to_string());
    for d in [root.join("sessions"), sdir.clone(), sdir.join("blobs")] {
        assert_eq!(mode(&d), 0o700, "{}", d.display());
    }
    for f in [
        root.join("store.json"),
        sdir.join("meta.json"),
        sdir.join("log.jsonl"),
        sdir.join("live.lock"),
        sdir.join("blobs").join(&blob.sha256),
    ] {
        assert_eq!(mode(&f), 0o600, "{}", f.display());
    }
    let store_json: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("store.json")).unwrap()).unwrap();
    assert_eq!(store_json, serde_json::json!({ "schema": SCHEMA_VERSION }));
    assert_eq!(SCHEMA_VERSION, 10);
}

#[test]
fn checking_liveness_never_cleans_a_scout_index_or_keeps_a_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let index = store
        .log_path(&id)
        .with_file_name("spill")
        .join("scout-index-test");
    fs::create_dir(&index).unwrap();
    assert!(store.is_live(&id).unwrap());
    drop(lock);
    assert!(!store.is_live(&id).unwrap());
    assert!(index.exists());
    assert!(store.lock_session(&id).unwrap().is_some());
    assert!(!index.exists());
}

#[test]
fn an_older_store_still_opens_and_a_newer_one_is_refused() {
    use fusor_protocol::AgentRole;

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let path = store.log_path(&id);
    drop((store, lock));
    let old = fs::read(&path).unwrap();
    let marker = tmp.path().join("store.json");
    fs::write(&marker, br#"{"schema":7}"#).unwrap();

    // Reading changes nothing. Opening moves the marker and leaves the records alone.
    fusor_store::SessionHistory::read(tmp.path()).unwrap();
    assert_eq!(fs::read(&marker).unwrap(), br#"{"schema":7}"#);
    let store = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(fs::read(&marker).unwrap(), br#"{"schema":10}"#);
    assert_eq!(fs::read(&path).unwrap(), old);

    // Only the record an older reader does not know asks for the new version.
    let lock = store.lock_session(&id).unwrap().unwrap();
    let none = LogEvent::RoleDisabled {
        role: AgentRole::Sidekick,
        from: None,
        unavailable: false,
        at_start: false,
    };
    store.append(&lock, &none).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let log = store.read_log(&id).unwrap();
    assert_eq!(log[1].event, none);
    assert_eq!(log.iter().map(|r| r.schema).collect::<Vec<_>>(), [2, 8, 2]);
    drop((store, lock));

    let newer = SCHEMA_VERSION + 1;
    let bytes = format!(r#"{{"schema":{newer}}}"#);
    fs::write(&marker, &bytes).unwrap();
    let refused = SessionStore::open(tmp.path()).unwrap_err().to_string();
    assert_eq!(
        refused,
        format!("session store schema {newer} is newer than the supported schema {SCHEMA_VERSION}")
    );
    assert_eq!(fs::read(&marker).unwrap(), bytes.as_bytes());
}

#[test]
fn migration_preserves_history_without_critic_delivery() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let path = store.log_path(&id);
    drop((store, lock));

    let old = concat!(
        r#"{"seq":0,"ts":"2026-12-19T00:00:00Z","schema":2,"event":{"type":"history_message","message":{"role":"user","content":[]}}}"#,
        "\n"
    );
    fs::write(&path, old).unwrap();
    let marker = tmp.path().join("store.json");
    for schema in [4, 6] {
        fs::write(&marker, format!(r#"{{"schema":{schema}}}"#)).unwrap();
        SessionStore::open(tmp.path()).unwrap();
        assert_eq!(fs::read(&marker).unwrap(), br#"{"schema":10}"#);
        assert_eq!(fs::read(&path).unwrap(), old.as_bytes());
    }
    let store = SessionStore::open(tmp.path()).unwrap();
    let event = &store.read_log(&id).unwrap()[0].event;
    assert!(matches!(
        event,
        LogEvent::HistoryMessage { review: None, .. }
    ));
    let lock = store.lock_session(&id).unwrap().unwrap();
    store.append(&lock, event).unwrap();
    assert_eq!(store.read_log(&id).unwrap()[1].schema, 2);
    assert!(!fs::read_to_string(&path).unwrap().contains("review"));
}

#[test]
fn a_schema_2_store_migrates_and_its_log_reads_unchanged() {
    use fusor_protocol::ErrorClass::{Dropped, PlanLimit, SignInEnded};
    use fusor_protocol::journal::{JournalEntry, PlanAnswer, PlanCause};
    use fusor_protocol::plan::PlanEntry;
    use fusor_protocol::{Billing, CompactionLink, Message, RequestMeta, Role, StopReason};

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let session = meta(Timestamp::now());
    let (id, lock) = store.create_session(&session).unwrap();
    let path = store.log_path(&id);
    let old = concat!(
        r#"{"seq":0,"ts":"2026-11-09T00:00:00Z","schema":2,"event":{"type":"session_ended","outcome":"completed"}}"#,
        "\n"
    );
    fs::write(&path, old).unwrap();
    let marker = tmp.path().join("store.json");
    fs::write(&marker, r#"{"schema":2}"#).unwrap();
    drop((store, lock));
    for _ in 0..2 {
        let store = SessionStore::open(tmp.path()).unwrap();
        assert_eq!(fs::read(&marker).unwrap(), br#"{"schema":10}"#);
        assert_eq!(fs::read(&path).unwrap(), old.as_bytes());
        assert_eq!(
            store.read_log(&id).unwrap()[0].event,
            ended(SessionOutcome::Completed)
        );
    }

    let store = SessionStore::open(tmp.path()).unwrap();
    let lock = store.lock_session(&id).unwrap().unwrap();
    let prefix = store.put_blob(&lock, b"prefix").unwrap();
    let turn = |max_tokens, billing| LogEvent::ModelTurn {
        draft: None,
        model: session.model.model.clone(),
        request: RequestMeta {
            effort: session.effort,
            cache_intent: session.cache_intent,
            cache_tier: session.cache_tier,
            max_tokens,
            prefix: prefix.clone(),
            message_count: 1,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![],
        },
        usage: Default::default(),
        cost_usd: Default::default(),
        stop: StopReason::EndTurn,
        duration_ms: 1,
        billing,
        compaction: None,
    };
    let error = |class, billing| LogEvent::ProviderError {
        class,
        attempt: 1,
        model: None,
        usage: None,
        message: None,
        billing,
        compaction: None,
    };
    let linked = |mut event| {
        match &mut event {
            LogEvent::ModelTurn { compaction, .. } | LogEvent::ProviderError { compaction, .. } => {
                *compaction = Some(CompactionLink { id: 1, messages: 2 });
            }
            _ => unreachable!(),
        }
        event
    };
    let plan = Some(Billing::Plan);
    let mut draft = turn(Some(1), None);
    if let LogEvent::ModelTurn { draft: saved, .. } = &mut draft {
        *saved = Some(prefix.clone());
    }
    let events = [
        (7, draft),
        (
            7,
            LogEvent::ReplyReleased {
                turn: 1,
                text: "answer".into(),
                progress: false,
            },
        ),
        (2, turn(Some(1), None)),
        (3, turn(Some(1), plan)),
        (3, turn(None, None)),
        (3, turn(None, plan)),
        (3, error(Dropped, plan)),
        (3, error(PlanLimit, None)),
        (3, error(SignInEnded, None)),
        (3, ended(SessionOutcome::Paused { class: PlanLimit })),
        (3, ended(SessionOutcome::Failed { class: SignInEnded })),
        (2, error(Dropped, None)),
        (2, ended(SessionOutcome::Failed { class: Dropped })),
        (4, linked(turn(None, plan))),
        (4, linked(error(PlanLimit, plan))),
    ];
    for (_, event) in &events {
        store.append(&lock, event).unwrap();
    }
    let cause = PlanCause::PlanLimit;
    let entries = [
        JournalEntry::Plan {
            entry: PlanEntry::Retract {
                step: "s1".parse().unwrap(),
                reason: "test".into(),
            },
        },
        JournalEntry::PlanAccessStopped {
            cause,
            tasks: vec![],
        },
        JournalEntry::PlanAccessAnswer {
            cause,
            answer: PlanAnswer::TryAgain,
        },
    ];
    for entry in &entries {
        store.journal_append(&lock, entry).unwrap();
    }
    drop((store, lock));
    let store = SessionStore::open(tmp.path()).unwrap();
    let lock = store.lock_session(&id).unwrap().unwrap();
    let resume = LogEvent::SessionResumed {
        model: session.model,
        fusor_version: session.fusor_version,
    };
    store.append(&lock, &resume).unwrap();
    store.journal_append(&lock, &entries[0]).unwrap();
    let log = store.read_log(&id).unwrap();
    assert_eq!(log.len(), events.len() + 2);
    for (record, (schema, event)) in log[1..].iter().zip(events) {
        assert_eq!((record.schema, &record.event), (schema, &event));
    }
    let last = log.last().unwrap();
    assert_eq!((last.schema, &last.event), (2, &resume));
    let journal = store.read_journal(&id).unwrap();
    assert_eq!(
        journal.iter().map(|r| r.schema).collect::<Vec<_>>(),
        [2, 3, 3, 2]
    );
    assert!(fs::read(&path).unwrap().starts_with(old.as_bytes()));
}

#[test]
fn append_then_read_round_trips_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let events = vec![
        LogEvent::SessionStarted {
            meta: meta(Timestamp::now()),
        },
        ended(SessionOutcome::Interrupted),
        ended(SessionOutcome::Completed),
    ];
    let seqs: Vec<u64> = events
        .iter()
        .map(|e| store.append(&lock, e).unwrap())
        .collect();
    assert_eq!(seqs, vec![0, 1, 2]);

    let records = store.read_log(&id).unwrap();
    assert_eq!(records.len(), 3);
    for (i, (rec, ev)) in records.iter().zip(&events).enumerate() {
        assert_eq!(rec.seq, i as u64);
        assert_eq!(rec.schema, 2);
        assert_eq!(&rec.event, ev);
    }

    // A fresh store (a new process) sees the same log and continues the sequence.
    let reopened = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(reopened.read_log(&id).unwrap(), records);
    assert_eq!(reopened.append(&lock, &events[0]).unwrap(), 3);
}

#[test]
fn one_log_with_old_and_new_lines_reads_whole() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let log = r#"{"seq":0,"ts":"2026-11-16T12:00:00Z","schema":2,"event":{"type":"provider_error","class":"dropped","attempt":1,"usage":{"input":10,"cache_write_5m":20,"cache_write_1h":30,"cache_read":40,"output":50,"thinking":null}}}
{"seq":1,"ts":"2026-12-14T12:00:00Z","schema":2,"event":{"type":"provider_error","class":"dropped","attempt":2,"usage":{"input":1,"cache_writes":{"30m":2,"12h":3},"cache_read":4,"output":5,"thinking":null}}}
"#;
    fs::write(store.log_path(&id), log).unwrap();
    let records = store.read_log(&id).unwrap();
    assert_eq!(records.len(), 2);
    for (record, tokens) in records.iter().zip([100, 10]) {
        let LogEvent::ProviderError {
            usage: Some(usage), ..
        } = &record.event
        else {
            panic!("missing usage on record {}", record.seq);
        };
        assert_eq!(usage.prompt_tokens(), tokens);
    }
    assert_eq!(
        store
            .append(&lock, &ended(SessionOutcome::Completed))
            .unwrap(),
        2
    );
}

#[test]
fn truncated_last_line_is_dropped_on_read() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Refused))
        .unwrap();

    let log = tmp
        .path()
        .join("sessions")
        .join(id.to_string())
        .join("log.jsonl");
    let mut f = OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(b"{\"seq\":2,\"ev").unwrap();
    drop(f);

    assert_eq!(store.read_log(&id).unwrap().len(), 2);
    // The same store instance must notice the torn tail, not glue onto it.
    assert_eq!(
        store
            .append(&lock, &ended(SessionOutcome::MaxTurns))
            .unwrap(),
        2
    );
    let records = store.read_log(&id).unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[2].event, ended(SessionOutcome::MaxTurns));
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.ends_with('\n'));
    for line in text.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }

    // A fresh store (the process restarted after the crash) recovers the same way.
    let mut f = OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(b"{\"seq\":3,\"ev").unwrap();
    drop(f);
    let reopened = SessionStore::open(tmp.path()).unwrap();
    assert_eq!(reopened.read_log(&id).unwrap().len(), 3);
    assert_eq!(
        reopened
            .append(&lock, &ended(SessionOutcome::Truncated))
            .unwrap(),
        3
    );
    assert_eq!(reopened.read_log(&id).unwrap().len(), 4);

    // A torn tail longer than the next record must be cut off, not just overwritten, both by
    // a store that already has the log open and by a restarted one.
    let long_tail = [b"{\"seq\":4,\"ev".as_slice(), &[b'x'; 4096]].concat();
    for (store, seq) in [(&store, 4), (&SessionStore::open(tmp.path()).unwrap(), 5)] {
        let mut f = OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(&long_tail).unwrap();
        drop(f);
        assert_eq!(store.read_log(&id).unwrap().len(), seq as usize);
        assert_eq!(
            store
                .append(&lock, &ended(SessionOutcome::Completed))
                .unwrap(),
            seq
        );
        assert_eq!(store.read_log(&id).unwrap().len(), seq as usize + 1);
        let text = fs::read_to_string(&log).unwrap();
        assert!(!text.contains("xxx"));
        assert!(text.ends_with('\n'));
    }
}

#[test]
fn corrupt_middle_line_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let log = tmp
        .path()
        .join("sessions")
        .join(id.to_string())
        .join("log.jsonl");
    // Damage the first line in place; the second line is intact.
    let mut bytes = fs::read(&log).unwrap();
    bytes[0] = b'X';
    fs::write(&log, &bytes).unwrap();

    assert!(matches!(store.read_log(&id), Err(StoreError::Corrupt(_))));
    // A restarted process must not skip it or truncate it away either.
    let fresh = SessionStore::open(tmp.path()).unwrap();
    assert!(matches!(
        fresh.append(&lock, &ended(SessionOutcome::Completed)),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(fs::read(&log).unwrap(), bytes);
}

#[test]
fn newer_schema_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("store.json"), br#"{"schema":11}"#).unwrap();
    match SessionStore::open(tmp.path()) {
        Err(StoreError::NewerSchema { found, supported }) => {
            assert_eq!((found, supported), (11, 10));
        }
        other => panic!("expected NewerSchema, got {other:?}"),
    }
}

static CALLS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn step0(_: &Path) -> io::Result<()> {
    CALLS.lock().unwrap().push(0);
    Ok(())
}

fn step1(_: &Path) -> io::Result<()> {
    CALLS.lock().unwrap().push(1);
    Ok(())
}

#[test]
fn migrate_runs_registered_steps_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let steps: [Migration; 2] = [step0, step1];
    migrate(tmp.path(), 0, &steps).unwrap();
    assert_eq!(*CALLS.lock().unwrap(), vec![0, 1]);
    let store_json: serde_json::Value =
        serde_json::from_slice(&fs::read(tmp.path().join("store.json")).unwrap()).unwrap();
    assert_eq!(store_json, serde_json::json!({ "schema": 2 }));
}

#[test]
fn put_blob_is_content_addressed_and_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let a = store.put_blob(&lock, b"same bytes").unwrap();
    let b = store.put_blob(&lock, b"same bytes").unwrap();
    assert_eq!(a, b);
    assert_eq!(a.len, 10);
    assert_eq!(
        a.sha256,
        "58100dc8fc06562ce3e578231dc948e083520ee49c4b4ee5a5a28bb4b4003feb"
    );
    let blobs = tmp
        .path()
        .join("sessions")
        .join(id.to_string())
        .join("blobs");
    let files: Vec<_> = fs::read_dir(&blobs).unwrap().collect();
    assert_eq!(files.len(), 1);

    // Streaming from a file gives the same address.
    let (mut spill, path) = store.spill_file(&lock).unwrap();
    assert_eq!(mode(&path), 0o600);
    spill.write_all(b"same bytes").unwrap();
    drop(spill);
    assert_eq!(store.put_blob_from_file(&lock, &path).unwrap(), a);
    assert_eq!(fs::read_dir(&blobs).unwrap().count(), 1);
    assert_eq!(store.get_blob(&id, &a, None).unwrap(), b"same bytes");
}

#[test]
fn get_blob_range_returns_slice() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let r = store.put_blob(&lock, b"abcdef").unwrap();
    assert_eq!(store.get_blob(&id, &r, Some(2..4)).unwrap(), b"cd");
    assert_eq!(store.get_blob(&id, &r, None).unwrap(), b"abcdef");
    assert!(store.get_blob(&id, &r, Some(4..9)).is_err());
}

#[test]
fn reopening_removes_only_abandoned_scout_index_directories() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    let (_, output) = store.spill_file(&lock).unwrap();
    let spill = output.parent().unwrap();
    let abandoned = spill.join("scout-index-abcd");
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join("index"), b"index").unwrap();
    fs::write(abandoned.join("index.lock"), b"partial").unwrap();
    let other = spill.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("index"), b"unrelated").unwrap();
    fs::write(spill.join("scout-index-file"), b"not a directory").unwrap();
    symlink(&other, spill.join("scout-index-link")).unwrap();
    symlink(&other, abandoned.join("link")).unwrap();

    assert!(store.lock_session(&id).unwrap().is_none());
    assert!(abandoned.exists());
    drop(lock);
    let reopened = store.lock_session(&id).unwrap().unwrap();
    assert!(!abandoned.exists());
    assert!(output.exists());
    assert!(spill.join("scout-index-file").is_file());
    assert!(spill.join("scout-index-link").is_symlink());
    assert_eq!(fs::read(other.join("index")).unwrap(), b"unrelated");
    drop(reopened);

    // Neither reopening nor gc may descend through a replaced spill root.
    let outside = tmp.path().join("outside");
    fs::rename(spill, &outside).unwrap();
    symlink(&outside, spill).unwrap();
    let unrelated = outside.join("scout-index-outside");
    fs::create_dir(&unrelated).unwrap();
    drop(store.lock_session(&id).unwrap().unwrap());
    store.gc(Duration::MAX, Timestamp::now()).unwrap();
    assert!(unrelated.is_dir());
}

#[test]
fn gc_removes_abandoned_scout_indexes_in_retained_sessions_only_when_idle() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let now = Timestamp::now();
    let (lead, lead_lock) = store.create_session(&meta(now)).unwrap();
    let child = SessionMeta {
        parent: Some(fusor_protocol::ParentRef {
            session: lead.to_string(),
            task: fusor_protocol::task::TaskId(1),
            attempt: 1,
        }),
        role: fusor_protocol::AgentRole::Sidekick,
        ..meta(now)
    };
    let (id, lock) = store.create_child_session(&lead_lock, &child).unwrap();
    let (_, output) = store.spill_file(&lock).unwrap();
    let index = output.with_file_name("scout-index-abcd");
    fs::create_dir(&index).unwrap();
    fs::write(index.join("index"), b"index").unwrap();
    fs::write(index.join("index.lock"), b"partial").unwrap();
    let gc = || store.gc(Duration::MAX, now).unwrap();
    assert_eq!(gc(), Default::default());
    assert!(index.exists());
    drop(lock);
    assert_eq!(gc(), Default::default());
    assert!(index.exists());
    drop(lead_lock);
    let report = gc();
    assert!(!index.exists());
    assert_eq!(report.bytes_freed, 12);
    assert!(report.errors.is_empty() && report.removed.is_empty());
    assert!(output.exists());
    assert_eq!(store.meta(&id).unwrap(), child);
    assert_eq!(gc(), Default::default());

    // A retained child with no lock file cannot safely be cleaned.
    fs::create_dir(&index).unwrap();
    fs::remove_file(store.log_path(&id).with_file_name("live.lock")).unwrap();
    gc();
    assert!(index.exists());
}

#[test]
fn gc_never_removes_a_live_session() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let now = Timestamp::now() + time::SignedDuration::days(365);
    let (live, live_lock) = store.create_session(&meta(old)).unwrap();
    let (dead, dead_lock) = store.create_session(&meta(old)).unwrap();
    store
        .append(&dead_lock, &ended(SessionOutcome::Completed))
        .unwrap();
    store.put_blob(&dead_lock, b"payload").unwrap();
    drop(dead_lock);
    // Created "now" from gc's point of view, so it is young however old its files are.
    let (young, young_lock) = store.create_session(&meta(now)).unwrap();
    drop(young_lock);

    let report = store.gc(Duration::from_secs(30 * 24 * 3600), now).unwrap();
    assert_eq!(report.removed, vec![dead]);
    assert_eq!(report.kept_live, vec![live]);
    assert!(report.bytes_freed > 0);

    let sessions = tmp.path().join("sessions");
    assert!(sessions.join(live.to_string()).exists());
    assert!(!sessions.join(dead.to_string()).exists());
    // Unlocked but younger than max_age: kept.
    assert!(sessions.join(young.to_string()).exists());
    // The holder of the live lock can keep writing to the session gc kept.
    assert_eq!(live_lock.id(), &live);
    store
        .append(&live_lock, &ended(SessionOutcome::Completed))
        .unwrap();
    store.put_blob(&live_lock, b"still here").unwrap();
    assert_eq!(store.read_log(&live).unwrap().len(), 1);
    drop(live_lock);
}

/// A store with one session holding one good record followed by the newline-terminated `line`.
fn session_with_committed_line(
    line: &str,
) -> (tempfile::TempDir, fusor_store::SessionId, LiveLock, Vec<u8>) {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let log = tmp
        .path()
        .join("sessions")
        .join(id.to_string())
        .join("log.jsonl");
    let mut f = OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(line.as_bytes()).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let bytes = fs::read(&log).unwrap();
    (tmp, id, lock, bytes)
}

fn log_bytes(root: &Path, id: &fusor_store::SessionId) -> Vec<u8> {
    fs::read(root.join("sessions").join(id.to_string()).join("log.jsonl")).unwrap()
}

#[test]
fn committed_newer_schema_line_is_refused_not_dropped() {
    let (tmp, id, lock, before) = session_with_committed_line(
        r#"{"seq":1,"ts":"2026-11-09T00:00:00Z","schema":11,"event":{"type":"future_thing","x":1}}"#,
    );
    let store = SessionStore::open(tmp.path()).unwrap();
    assert!(matches!(
        store.read_log(&id),
        Err(StoreError::NewerSchema {
            found: 11,
            supported: 10
        })
    ));
    assert!(matches!(
        store.append(&lock, &ended(SessionOutcome::Completed)),
        Err(StoreError::NewerSchema {
            found: 11,
            supported: 10
        })
    ));
    assert_eq!(log_bytes(tmp.path(), &id), before);
}

#[test]
fn a_decodable_future_line_is_also_refused_without_truncation() {
    let (tmp, id, lock, before) = session_with_committed_line(
        r#"{"seq":1,"ts":"2026-11-09T00:00:00Z","schema":11,"event":{"type":"session_ended","outcome":"completed"}}"#,
    );
    let store = SessionStore::open(tmp.path()).unwrap();
    assert!(matches!(
        store.read_log(&id),
        Err(StoreError::NewerSchema {
            found: 11,
            supported: 10
        })
    ));
    assert!(matches!(
        store.append(&lock, &ended(SessionOutcome::Completed)),
        Err(StoreError::NewerSchema { .. })
    ));
    assert_eq!(log_bytes(tmp.path(), &id), before);
}

#[test]
fn committed_unparseable_record_is_corrupt_not_dropped() {
    let (tmp, id, lock, before) = session_with_committed_line(
        r#"{"seq":1,"ts":"2026-11-09T00:00:00Z","schema":1,"event":{"type":"future_thing","x":1}}"#,
    );
    let store = SessionStore::open(tmp.path()).unwrap();
    assert!(matches!(store.read_log(&id), Err(StoreError::Corrupt(_))));
    assert!(matches!(
        store.append(&lock, &ended(SessionOutcome::Completed)),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(log_bytes(tmp.path(), &id), before);
}

#[test]
fn refused_store_is_left_unmodified() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("store.json"), br#"{"schema":11}"#).unwrap();
    let before = fs::metadata(tmp.path()).unwrap().permissions().mode();
    assert!(matches!(
        SessionStore::open(tmp.path()),
        Err(StoreError::NewerSchema { .. })
    ));
    let names: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec!["store.json"]);
    assert_eq!(
        fs::read(tmp.path().join("store.json")).unwrap(),
        br#"{"schema":11}"#
    );
    assert_eq!(
        fs::metadata(tmp.path()).unwrap().permissions().mode(),
        before
    );
}

#[test]
fn open_sets_sessions_private_but_keeps_an_existing_roots_mode() {
    // An existing root keeps its mode; an existing sessions/ is made private.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("existing");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir(root.join("sessions")).unwrap();
    fs::set_permissions(root.join("sessions"), fs::Permissions::from_mode(0o755)).unwrap();
    SessionStore::open(&root).unwrap();
    assert_eq!(mode(&root), 0o755);
    assert_eq!(mode(&root.join("sessions")), 0o700);

    // A root that open creates is private.
    let fresh = tmp.path().join("fresh");
    SessionStore::open(&fresh).unwrap();
    assert_eq!(mode(&fresh), 0o700);
    assert_eq!(mode(&fresh.join("sessions")), 0o700);
}

#[test]
fn gc_ignores_non_canonical_session_names() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let (id, lock) = store.create_session(&meta(old)).unwrap();
    drop(lock);
    let sessions = tmp.path().join("sessions");
    // The same id in simple (unhyphenated) form is not a directory the store made.
    let simple = id.to_string().replace('-', "");
    fs::rename(sessions.join(id.to_string()), sessions.join(&simple)).unwrap();

    let now = Timestamp::now() + time::SignedDuration::days(365);
    let report = store.gc(Duration::from_secs(24 * 3600), now).unwrap();
    assert!(report.removed.is_empty());
    assert!(sessions.join(&simple).exists());
}

#[test]
fn gc_skips_a_session_it_cannot_read_and_continues() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let old = "2026-01-01T00:00:00Z".parse().unwrap();
    let (bad, lock) = store.create_session(&meta(old)).unwrap();
    drop(lock);
    let (good, lock) = store.create_session(&meta(old)).unwrap();
    drop(lock);
    let blobs = tmp
        .path()
        .join("sessions")
        .join(bad.to_string())
        .join("blobs");
    fs::set_permissions(&blobs, fs::Permissions::from_mode(0o000)).unwrap();

    let now = Timestamp::now() + time::SignedDuration::days(365);
    let report = store.gc(Duration::from_secs(24 * 3600), now);
    fs::set_permissions(&blobs, fs::Permissions::from_mode(0o700)).unwrap();
    let report = report.unwrap();
    assert_eq!(report.removed, vec![good]);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].0, bad.to_string());
    assert!(blobs.exists());
}

#[test]
fn continue_picks_the_latest_lead_in_this_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (here, there) = (base.join("here"), base.join("there"));
    fs::create_dir_all(&here).unwrap();
    fs::create_dir_all(&there).unwrap();
    let store = SessionStore::open(&base.join("fusor")).unwrap();
    let in_repo = |root: &Path| SessionMeta {
        cwd: root.to_path_buf(),
        project_root: root.to_path_buf(),
        ..meta(Timestamp::now())
    };
    assert_eq!(store.latest_lead_in(&here).unwrap(), None);
    let (old, old_lock) = store.create_session(&in_repo(&here)).unwrap();
    let (mine, mine_lock) = store.create_session(&in_repo(&here)).unwrap();
    // A sidekick of this repo's session, newer than it, is not a lead.
    let mut child = in_repo(&here);
    child.parent = Some(fusor_protocol::ParentRef {
        session: mine.to_string(),
        task: fusor_protocol::task::TaskId(1),
        attempt: 1,
    });
    child.role = fusor_protocol::AgentRole::Sidekick;
    store.create_child_session(&mine_lock, &child).unwrap();
    // A newer session in another repo is ignored.
    let (theirs, _l) = store.create_session(&in_repo(&there)).unwrap();
    drop((old_lock, mine_lock));

    assert_eq!(store.latest_lead_in(&here).unwrap(), Some(mine));
    assert_ne!(Some(old), store.latest_lead_in(&here).unwrap());
    // Through another spelling of the same folder too.
    let dotted = here.join("..").join("here");
    assert_eq!(store.latest_lead_in(&dotted).unwrap(), Some(mine));
    // The whole store's latest lead is the other repo's.
    assert_eq!(store.latest_lead().unwrap(), Some(theirs));
}

#[test]
fn meta_timestamp_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let meta = meta("2026-12-31T19:00:00.000000001-05:00".parse().unwrap());
    let (id, _lock) = store.create_session(&meta).unwrap();
    let path = tmp
        .path()
        .join("sessions")
        .join(id.to_string())
        .join("meta.json");
    let contents = fs::read_to_string(path).unwrap();
    assert_eq!(
        contents,
        r#"{
  "created_at": "2027-01-01T00:00:00.000000001Z",
  "cwd": "/work",
  "project_root": "/work",
  "model": {
    "provider": "anthropic",
    "model": "claude-opus-5-5"
  },
  "effort": "medium",
  "cache_intent": "long",
  "cache_tier": "1h",
  "unattended": true,
  "fusor_version": "0.0.1",
  "parent": null,
  "role": "lead",
  "approve_exec_config": false
}"#
    );
    assert_eq!(
        serde_json::from_str::<SessionMeta>(&contents).unwrap(),
        meta
    );
}

#[test]
fn gc_keeps_exact_age_and_saturates_excessive_limits() {
    // Make metadata newer than the directory, so its timestamp determines the age.
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let meta = meta("2200-01-01T00:00:00.999999999Z".parse().unwrap());
    let (id, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let now = "2200-01-01T00:00:01Z".parse().unwrap();
    for limit in [Duration::MAX, Duration::from_nanos(1)] {
        assert_eq!(store.gc(limit, now).unwrap(), Default::default());
    }
    assert_eq!(store.gc(Duration::ZERO, now).unwrap().removed, [id]);
}

#[test]
fn following_the_log_reads_only_new_complete_records() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::open(tmp.path()).unwrap();
    let (id, lock) = store.create_session(&meta(Timestamp::now())).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Truncated))
        .unwrap();
    let start = store.log_end(&id).unwrap();
    store
        .append(&lock, &ended(SessionOutcome::Completed))
        .unwrap();
    let (records, end) = store.read_log_from(&id, start).unwrap();
    assert_eq!(records, store.read_log(&id).unwrap()[1..]);
    OpenOptions::new()
        .append(true)
        .open(store.log_path(&id))
        .unwrap()
        .write_all(b"{")
        .unwrap();
    assert_eq!(store.read_log_from(&id, end).unwrap(), (vec![], end));
    store
        .append(&lock, &ended(SessionOutcome::Interrupted))
        .unwrap();
    assert_eq!(
        store.read_log_from(&id, end).unwrap().0,
        store.read_log(&id).unwrap()[2..]
    );
}
