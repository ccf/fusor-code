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
                    billing: None,
                },
            ),
        ];
        assert_eq!(
            billed_costs(&log, &prices).collect::<Vec<_>>(),
            [Some(expected)]
        );
    }
}

mod billing {
    use fusor_agent::billed_costs;
    use fusor_protocol::{
        BlobRef, CacheIntent, CacheTier, Effort, ErrorClass, LogEvent, Message, ModelRef,
        ProviderId, RequestMeta, Role, StopReason, Timestamp, Usage,
    };
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table, turn_cost};
    use fusor_store::LogRecord;
    use rust_decimal::Decimal;

    fn model(name: &str) -> ModelRef {
        ModelRef {
            provider: ProviderId::OpenAi,
            model: name.into(),
        }
    }

    fn turn(cost_usd: Decimal) -> LogEvent {
        LogEvent::ModelTurn {
            model: "gpt-6-luna".into(),
            request: RequestMeta {
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::H12,
                max_tokens: Some(4096),
                prefix: BlobRef {
                    sha256: "00ff".into(),
                    len: 42,
                },
                message_count: 1,
            },
            message: Message {
                role: Role::Assistant,
                content: vec![],
            },
            usage: Usage::default(),
            cost_usd,
            stop: StopReason::EndTurn,
            duration_ms: 1,
            billing: None,
        }
    }

    fn failure(model: ModelRef, usage: Option<Usage>) -> LogEvent {
        LogEvent::ProviderError {
            class: ErrorClass::Overloaded,
            attempt: 1,
            model: Some(model),
            usage,
            message: None,
            billing: None,
        }
    }

    fn log(events: impl IntoIterator<Item = LogEvent>) -> Vec<LogRecord> {
        events
            .into_iter()
            .enumerate()
            .map(|(seq, event)| LogRecord {
                seq: seq as u64,
                ts: Timestamp::now(),
                schema: 2,
                event,
            })
            .collect()
    }

    #[test]
    fn a_key_logs_billed_costs_are_unchanged() {
        let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        let priced = model("gpt-6-luna");
        let usage = Usage {
            input: 10_000,
            ..Usage::default()
        };
        let cost = turn_cost(prices.require_ref(&priced).unwrap(), &usage);
        let log = log([
            turn(Decimal::new(50, 2)),
            failure(priced.clone(), Some(usage)),
            failure(model("no-such-model"), Some(usage)),
            failure(priced, None),
        ]);
        assert_eq!(
            billed_costs(&log, &prices).collect::<Vec<_>>(),
            [Some(Decimal::new(50, 2)), Some(cost), None]
        );
    }

    #[test]
    fn a_resumed_session_prices_no_plan_attempt() {
        use fusor_agent::has_plan_records;
        use fusor_protocol::Billing;

        let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        let priced = model("gpt-6-luna");
        let usage = Usage {
            input: 10_000,
            ..Usage::default()
        };
        let cost = turn_cost(prices.require_ref(&priced).unwrap(), &usage);
        assert!(cost > Decimal::ZERO);
        let metered = Decimal::new(50, 2);
        // A nonzero cost catches a reader that ignores the mark.
        let marked = Decimal::new(999, 2);
        let mut records = log([
            turn(metered),
            turn(marked),
            failure(priced.clone(), Some(usage)),
            failure(model("no-such-model"), Some(usage)),
            failure(priced, Some(usage)),
        ]);
        let unmarked = records.clone();
        for record in &mut records[1..4] {
            match &mut record.event {
                LogEvent::ModelTurn { billing, .. } | LogEvent::ProviderError { billing, .. } => {
                    *billing = Some(Billing::Plan);
                }
                _ => unreachable!(),
            }
        }
        let costs = billed_costs(&records, &prices).collect::<Vec<_>>();
        assert_eq!(costs, [Some(metered), Some(cost)]);
        let total: Decimal = costs.into_iter().flatten().sum();
        assert_eq!(total, metered + cost);
        let all = billed_costs(&unmarked, &prices).collect::<Vec<_>>();
        assert_eq!(
            all,
            [Some(metered), Some(marked), Some(cost), None, Some(cost)]
        );
        assert_eq!(
            all.into_iter().flatten().sum::<Decimal>(),
            total + marked + cost
        );
        assert!(has_plan_records(&records));
        assert!(has_plan_records(&records[1..2]));
        assert!(has_plan_records(&records[2..3]));
        assert!(!has_plan_records(&unmarked));
        if let LogEvent::ProviderError { usage, .. } = &mut records[2].event {
            *usage = None;
        }
        assert!(has_plan_records(&records[2..3]));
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

mod origins {
    use super::*;
    use fusor_protocol::{
        AgentRole, CacheIntent, CacheTier, ContentBlock, Effort, Message, ModelRef, ProviderId,
        RequestMeta, Role, SessionMeta, StopReason, Timestamp, Usage,
    };
    use fusor_provider::{Destination, ModelRequest, openrouter};
    use serde_json::json;

    const OPUS: &str = "anthropic/claude-opus-5.5";
    const LUNA: &str = "openai/gpt-6-luna";

    fn model(provider: ProviderId, name: &str) -> ModelRef {
        ModelRef {
            provider,
            model: name.into(),
        }
    }

    // Each turn has a fresh prompt, an optional change before the request, and
    // a reply that logs only its bare model id.
    fn rebuild(start: bool, turns: &[(&str, Option<LogEvent>)]) -> Vec<ModelRequest> {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("fusor")).unwrap();
        let meta = SessionMeta {
            created_at: Timestamp::now(),
            cwd: "/repo".into(),
            project_root: "/repo".into(),
            model: model(ProviderId::OpenRouter, OPUS),
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H1,
            unattended: false,
            fusor_version: "0.0.1".into(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let (id, lock) = store.create_session(&meta).unwrap();
        let prefix = store
            .put_blob(&lock, br#"{"tools":[],"system":[]}"#)
            .unwrap();
        let append = |event: &LogEvent| store.append(&lock, event).unwrap();
        if start {
            append(&LogEvent::SessionStarted { meta });
        }
        let text = |s: &str| ContentBlock::Text {
            text: s.into(),
            extra: Default::default(),
        };
        for (i, (name, event)) in turns.iter().enumerate() {
            if let Some(event) = event {
                append(event);
            }
            append(&LogEvent::HistoryMessage {
                message: Message {
                    role: Role::User,
                    content: vec![text("next")],
                },
                instructions: None,
                typed: None,
            });
            append(&LogEvent::ModelTurn {
                model: (*name).into(),
                request: RequestMeta {
                    effort: Effort::Medium,
                    cache_intent: CacheIntent::Long,
                    cache_tier: CacheTier::H1,
                    max_tokens: Some(1000),
                    prefix: prefix.clone(),
                    message_count: (2 * i + 1) as u32,
                },
                message: Message {
                    role: Role::Assistant,
                    content: vec![
                        ContentBlock::Raw(
                            json!({"type":"reasoning.text","text":format!("detail {i}")}),
                        ),
                        text("answer"),
                    ],
                },
                usage: Usage::default(),
                cost_usd: Default::default(),
                stop: StopReason::EndTurn,
                duration_ms: 0,
                billing: None,
            });
        }
        rebuild_requests(&store, &id).unwrap()
    }

    #[test]
    fn a_log_with_no_start_record_gives_no_origins() {
        let reqs = rebuild(false, &[(OPUS, None), (LUNA, None)]);
        assert_eq!(reqs[0].origins, [None]);
        assert_eq!(reqs[1].origins, [None, None, None]);
    }

    #[test]
    fn a_turn_logged_with_no_switch_record_is_filed_under_its_own_vendor() {
        let reqs = rebuild(true, &[(OPUS, None), (LUNA, None), (LUNA, None)]);
        let req = &reqs[2];
        assert_eq!(
            req.origins,
            [
                None,
                Some(Destination::at(ProviderId::OpenRouter, OPUS)),
                None,
                Some(Destination::at(ProviderId::OpenRouter, LUNA)),
                None,
            ]
        );
        let body = openrouter::build_body(req, false);
        assert!(body["messages"][1].get("reasoning_details").is_none());
        assert_eq!(body["messages"][1]["content"], "answer");
        assert_eq!(
            body["messages"][3]["reasoning_details"],
            json!([{"type":"reasoning.text","text":"detail 1"}])
        );
    }

    #[test]
    fn only_a_lead_switch_or_resume_changes_the_provider_of_later_replies() {
        let change = |role| LogEvent::ModelSwitch {
            role,
            from: Some(model(ProviderId::OpenRouter, OPUS)),
            to: model(ProviderId::OpenAi, "gpt-6-luna"),
            fusion: None,
            profile: None,
            prompt_tokens: 100,
            estimate_usd: None,
            confirmed: true,
        };
        let resumed = model(ProviderId::Anthropic, "claude-opus-5-5");
        let reqs = rebuild(
            true,
            &[
                (OPUS, Some(change(AgentRole::Sidekick))),
                ("gpt-6-luna", Some(change(AgentRole::Lead))),
                (
                    &resumed.model,
                    Some(LogEvent::SessionResumed {
                        model: resumed.clone(),
                        fusor_version: "test".into(),
                    }),
                ),
                (&resumed.model, None),
            ],
        );
        assert_eq!(
            reqs[3].origins,
            [
                None,
                Some(Destination::at(ProviderId::OpenRouter, OPUS)),
                None,
                Some(Destination::at(ProviderId::OpenAi, "gpt-6-luna")),
                None,
                Some(Destination::of(&resumed)),
                None,
            ]
        );
    }
}
