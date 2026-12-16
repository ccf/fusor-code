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

#[test]
fn a_failure_with_no_model_after_a_lead_switch_is_priced_at_the_switched_model() {
    use fusor_agent::billed_costs;
    use fusor_protocol::{
        AgentRole, CacheIntent, CacheTier, Effort, ErrorClass, ModelRef, ProviderId, SessionMeta,
        Timestamp, Usage,
    };
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table, turn_cost};
    use fusor_store::LogRecord;

    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let first = ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-opus-5-5".into(),
    };
    let second = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let usage = Usage {
        input: 10_000,
        ..Usage::default()
    };
    let cost = |model| turn_cost(prices.require_ref(model).unwrap(), &usage);
    assert_ne!(cost(&first), cost(&second));
    let ts = Timestamp::now();
    let record = |seq, event| LogRecord {
        seq,
        ts,
        schema: 1,
        event,
    };
    let meta = SessionMeta {
        created_at: ts,
        cwd: "/repo".into(),
        project_root: "/repo".into(),
        model: first.clone(),
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        cache_tier: CacheTier::H1,
        unattended: false,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: AgentRole::Lead,
        approve_exec_config: false,
    };
    for (role, expected) in [
        (AgentRole::Lead, cost(&second)),
        (AgentRole::Sidekick, cost(&first)),
    ] {
        let log = [
            record(1, LogEvent::SessionStarted { meta: meta.clone() }),
            record(
                2,
                LogEvent::ModelSwitch {
                    role,
                    from: Some(first.clone()),
                    to: second.clone(),
                    fusion: None,
                    profile: None,
                    prompt_tokens: 10_000,
                    estimate_usd: None,
                    confirmed: false,
                },
            ),
            record(
                3,
                LogEvent::ProviderError {
                    class: ErrorClass::Dropped,
                    attempt: 1,
                    model: None,
                    usage: Some(usage),
                    message: None,
                },
            ),
        ];
        assert_eq!(
            billed_costs(&log, &prices).collect::<Vec<_>>(),
            [Some(expected)]
        );
    }
}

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
