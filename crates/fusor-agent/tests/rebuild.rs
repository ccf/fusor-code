//! A session log written before models named their provider still rebuilds (Ruling P3).
//!
//! `fixtures/old_log` was written by `main` at 12b27ad, before Task 1 of plan 3: a lead
//! session on `claude-opus-5-5` with a `FakeProvider` (a Read, a Glob, then an end of
//! turn). `requests.json` holds the Messages API body of each request the provider
//! received, as `fusor_provider::anthropic::build_body` wrote it then.

use std::path::{Path, PathBuf};

use fusor_agent::rebuild_requests;
use fusor_protocol::LogEvent;
use fusor_provider::anthropic::build_body;
use fusor_provider::prefix::{parse_prefix, prefix_bytes};
use fusor_store::{SessionId, SessionStore};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old_log")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn old_logs_still_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    copy_dir(&fixture().join("fusor"), &tmp.path().join("fusor"));
    let store = SessionStore::open(&tmp.path().join("fusor")).unwrap();
    let id: SessionId = std::fs::read_to_string(fixture().join("session_id"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let rebuilt = rebuild_requests(&store, &id).unwrap();
    assert_eq!(rebuilt.len(), 3);
    let bodies: Vec<_> = rebuilt.iter().map(build_body).collect();
    let want = std::fs::read(fixture().join("requests.json")).unwrap();
    assert_eq!(
        serde_json::to_vec_pretty(&bodies).unwrap(),
        want,
        "the rebuilt requests differ from those sent"
    );

    // The neutral prefix writes the very blobs the old log holds, and reads them back.
    for (record, req) in store
        .read_log(&id)
        .unwrap()
        .into_iter()
        .filter_map(|r| match r.event {
            LogEvent::ModelTurn { request, .. } => Some(request),
            _ => None,
        })
        .zip(&rebuilt)
    {
        let blob = store.get_blob(&id, &record.prefix, None).unwrap();
        assert_eq!(prefix_bytes(req), blob);
        let (system, tools) = parse_prefix(&blob).unwrap();
        assert_eq!((system, tools), (req.system.clone(), req.tools.clone()));
    }
}
