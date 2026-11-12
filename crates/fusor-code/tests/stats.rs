//! `fusor stats`: per-model usage and cost from the session log, cold resumes and
//! unexpected cache misses.

mod common;

use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use common::{Env, end_turn, events, tool_call, usage};
use fusor_protocol::{
    BlobRef, CacheTtl, ContentBlock, Effort, LogEvent, Message, ModelRef, ProviderId, RequestMeta,
    Role, SessionMeta, StopReason, Usage,
};
use fusor_store::{LogRecord, SCHEMA_VERSION, SessionStore};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn json_out(out: &[u8]) -> Value {
    serde_json::from_slice(out).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(out)))
}

fn decimal(v: &Value) -> Decimal {
    Decimal::from_str(v.as_str().unwrap_or_else(|| panic!("{v}"))).unwrap()
}

#[test]
fn stats_totals_match_the_session_log() {
    let env = Env::new();
    env.respond_then(
        tool_call(
            "toolu_1",
            "Glob",
            json!({"pattern": "*"}),
            usage(120, 2000, 0, 40),
        ),
        end_turn("done", usage(30, 100, 2000, 25)),
    );
    let run = env
        .fusor()
        .args(["-p", "list files", "--land", "in-place", "--trust"])
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0), "{run:?}");

    let log = env.log();
    let turns = events(&log, "model_turn");
    assert_eq!(turns.len(), 2);
    let logged: Decimal = turns.iter().map(|t| decimal(&t["cost_usd"])).sum();
    let sum = |field: &str| -> u64 {
        turns
            .iter()
            .map(|t| t["usage"][field].as_u64().unwrap())
            .sum()
    };

    let out = env
        .fusor()
        .args(["stats", "last", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    let id = env.sessions()[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(v["session_id"], id);
    assert_eq!(decimal(&v["total"]["cost_usd"]), logged);
    let model = &v["models"]["claude-opus-5-5"];
    assert_eq!(decimal(&model["cost_usd"]), logged);
    for field in [
        "input",
        "cache_write_5m",
        "cache_write_1h",
        "cache_read",
        "output",
    ] {
        assert_eq!(model[field].as_u64().unwrap(), sum(field), "{field}");
        assert_eq!(v["total"][field].as_u64().unwrap(), sum(field), "{field}");
    }
    assert_eq!(v["wasted_spend_usd"], Value::Null);
    assert_eq!(v["lead_only_range_usd"], Value::Null);

    // By id as well, and as text.
    let by_id = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(json_out(&by_id.stdout), v);
    let text = env.fusor().args(["stats", "last"]).output().unwrap();
    assert_eq!(text.status.code(), Some(0));
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("claude-opus-5-5"), "{text}");
    assert!(text.contains(&logged.to_string()), "{text}");
}

#[test]
fn stats_flag_unexpected_cache_miss() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let same = prefix("a");
        vec![
            // Turn 1 writes the cache.
            turn(
                t0,
                1_000,
                same.clone(),
                Usage {
                    input: 10,
                    cache_write_1h: 5000,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 2 starts 90 s after turn 1 ended, same prefix, under the 1 h TTL: the
            // cache should have hit.
            turn(
                t0 + Duration::seconds(91),
                1_000,
                same.clone(),
                Usage {
                    input: 5010,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 3 starts 2 h after turn 2 ended: the cache expired.
            turn(
                t0 + Duration::seconds(91 + 7_201),
                1_000,
                same.clone(),
                Usage {
                    input: 5040,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 4 hits.
            turn(
                t0 + Duration::seconds(91 + 7_201 + 10),
                1_000,
                same,
                Usage {
                    input: 5,
                    cache_read: 5040,
                    output: 20,
                    ..Usage::default()
                },
            ),
            // Turn 5 has a new prefix: a cold resume, whatever the gap.
            turn(
                t0 + Duration::seconds(91 + 7_201 + 20),
                1_000,
                prefix("b"),
                Usage {
                    input: 5100,
                    output: 20,
                    ..Usage::default()
                },
            ),
        ]
    });

    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn": 2, "gap_secs": 90, "ttl": "1h"}]),
        "{v:#}"
    );
    assert_eq!(v["cold_resumes"]["count"], 2, "{v:#}");
    assert_eq!(
        v["cold_resumes"]["turns"],
        json!([
            {"turn": 3, "gap_secs": 7200, "ttl": "1h", "prefix_changed": false},
            {"turn": 5, "gap_secs": 9, "ttl": "1h", "prefix_changed": true}
        ]),
        "{v:#}"
    );

    let text = env.fusor().args(["stats", &id]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("unexpected cache miss"), "{text}");
    assert!(text.contains("7200"), "{text}");
}

#[test]
fn stats_survive_a_duration_too_large_to_subtract() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let same = prefix("a");
        let u = Usage {
            input: 10,
            output: 20,
            ..Usage::default()
        };
        vec![
            turn(t0, 1_000, same.clone(), u),
            // A start time that cannot be computed: no miss is classified for it.
            turn(t0 + Duration::seconds(30), u64::MAX, same.clone(), u),
            // The next turn still measures its gap from the end of that one.
            turn(t0 + Duration::seconds(60), 1_000, same, u),
        ]
    });
    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["turns"], 3);
    assert_eq!(
        v["unexpected_misses"],
        json!([{"turn": 3, "gap_secs": 29, "ttl": "1h"}]),
        "{v:#}"
    );
    assert_eq!(v["cold_resumes"]["count"], 0, "{v:#}");
}

#[test]
fn stats_cost_that_overflows_is_unknown_not_a_panic() {
    let env = Env::new();
    let id = write_log(&env, |t0| {
        let u = Usage {
            input: 10,
            output: 20,
            ..Usage::default()
        };
        let mut a = turn(t0, 1_000, prefix("a"), u);
        let mut b = turn(t0 + Duration::seconds(30), 1_000, prefix("a"), u);
        for (_, e) in [&mut a, &mut b] {
            if let LogEvent::ModelTurn { cost_usd, .. } = e {
                *cost_usd = Decimal::MAX;
            }
        }
        vec![a, b]
    });
    let out = env.fusor().args(["stats", &id, "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let v = json_out(&out.stdout);
    assert_eq!(v["turns"], 2, "{v:#}");
    assert_eq!(v["total"]["cost_usd"], Value::Null, "{v:#}");
    let text = env.fusor().args(["stats", &id]).output().unwrap();
    assert_eq!(text.status.code(), Some(0), "{text:?}");
}

#[test]
fn stats_of_an_unknown_session_fails() {
    let env = Env::new();
    let out = env.fusor().args(["stats", "last"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let out = env.fusor().args(["stats", "not-a-uuid"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}

fn prefix(tag: &str) -> BlobRef {
    BlobRef {
        sha256: tag.repeat(64),
        len: 100,
    }
}

/// A `ModelTurn` that ended at `ended` after `ms` milliseconds.
fn turn(ended: DateTime<Utc>, ms: u64, prefix: BlobRef, usage: Usage) -> (DateTime<Utc>, LogEvent) {
    let event = LogEvent::ModelTurn {
        model: "claude-opus-5-5".into(),
        request: RequestMeta {
            effort: Effort::Medium,
            cache_ttl: CacheTtl::OneHour,
            max_tokens: 64_000,
            prefix,
            message_count: 1,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "ok".into(),
                extra: Default::default(),
            }],
        },
        usage,
        cost_usd: Decimal::new(1, 3),
        stop: StopReason::ToolUse,
        duration_ms: ms,
    };
    (ended, event)
}

/// Creates a session and replaces its log with `turns`, timestamped as given.
fn write_log(
    env: &Env,
    turns: impl FnOnce(DateTime<Utc>) -> Vec<(DateTime<Utc>, LogEvent)>,
) -> String {
    let store = Arc::new(SessionStore::open(&env.fusor_dir()).unwrap());
    let t0: DateTime<Utc> = "2026-11-01T10:00:00Z".parse().unwrap();
    let meta = SessionMeta {
        created_at: t0,
        cwd: PathBuf::from("/tmp"),
        project_root: PathBuf::from("/tmp"),
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        },
        effort: Effort::Medium,
        cache_ttl: CacheTtl::OneHour,
        unattended: true,
        fusor_version: "0.0.1".into(),
        parent: None,
        role: fusor_protocol::AgentRole::Lead,
        approve_exec_config: false,
    };
    let (id, lock) = store.create_session(&meta).unwrap();
    drop(lock);
    let mut lines = String::new();
    let mut records = vec![(t0, LogEvent::SessionStarted { meta })];
    records.extend(turns(t0));
    for (seq, (ts, event)) in records.into_iter().enumerate() {
        let record = LogRecord {
            seq: seq as u64,
            ts,
            schema: SCHEMA_VERSION,
            event,
        };
        lines.push_str(&serde_json::to_string(&record).unwrap());
        lines.push('\n');
    }
    let dir = env.fusor_dir().join("sessions").join(id.to_string());
    fs::write(dir.join("log.jsonl"), lines).unwrap();
    id.to_string()
}
