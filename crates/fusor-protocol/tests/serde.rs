use std::time::Duration;

use fusor_protocol::task::TaskId;
use fusor_protocol::{
    AgentRole, AskClass, BlobRef, CacheIntent, CacheTier, CacheWrites, CompactionReason,
    ContentBlock, Decision, Effort, ErrorClass, InstructionPlacement, LogEvent, Message, ModelRef,
    ParentRef, ProviderId, RequestMeta, Role, SessionMeta, SessionOutcome, StopReason, Usage,
};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

#[test]
fn instruction_placements_preserve_skill_records_and_legacy_files() {
    for placement in [
        json!({"block":0, "paths":["a/CLAUDE.md"]}),
        json!({"block":0, "paths":[], "skill":{"kind":"changes"}}),
        json!({"block":1, "paths":[], "skill":{
            "kind":"invocation", "name":"notes", "id":"call_1",
            "source":"skills/notes/SKILL.md", "version":"v1",
            "allowed_tools":["Read"], "disallowed_tools":["Write"]
        }}),
    ] {
        let decoded: InstructionPlacement = serde_json::from_value(placement.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), placement);
    }
}

#[test]
fn families_resolve_the_two_intents_to_their_own_tiers() {
    use fusor_protocol::CacheIntent::{Long, Short};
    use fusor_protocol::CacheTier::{Auto, H1, H12, M5, M30};
    use fusor_protocol::TierFamily::{Anthropic, OpenAiTimed, ProviderDecided};

    for (family, short, long) in [
        (Anthropic, M5, H1),
        (OpenAiTimed, M30, H12),
        (ProviderDecided, Auto, Auto),
    ] {
        assert_eq!(family.resolve(Short), short);
        assert_eq!(family.resolve(Long), long);
        for tier in family.tiers() {
            assert_eq!(family.resolve(tier.intent()), *tier);
        }
    }
    for (tier, name, seconds, refreshes) in [
        (M5, "5m", Some(300), true),
        (H1, "1h", Some(3600), true),
        (M30, "30m", Some(1800), true),
        (H12, "12h", Some(43200), false),
        (Auto, "auto", None, false),
    ] {
        assert_eq!(serde_json::to_value(tier).unwrap(), json!(name));
        assert_eq!(tier.as_str(), name);
        assert_eq!(tier.lifetime(), seconds.map(Duration::from_secs));
        assert_eq!(tier.read_refreshes(), refreshes);
    }
}

#[test]
fn cache_writes_accumulate_across_families_and_saturate() {
    use fusor_protocol::CacheTier::{Auto, H1, H12, M5, M30};
    let mut usage = Usage::default();
    for (tier, n) in [(M5, 1), (H1, 2), (M30, 3), (H12, 4), (Auto, 5)] {
        usage.add(&Usage::with_write(tier, n));
        assert_eq!(usage.cache_writes.get(tier), n);
    }
    assert_eq!(usage.cache_writes.short(), 9);
    assert_eq!(usage.cache_writes.long(), 6);
    assert_eq!(usage.cache_writes.total(), 15);
    usage.cache_writes.add(M30, u64::MAX);
    usage.cache_writes.add(H1, u64::MAX);
    assert_eq!(usage.cache_writes.short(), u64::MAX);
    assert_eq!(usage.cache_writes.long(), u64::MAX);
    assert_eq!(usage.prompt_tokens(), u64::MAX);
}

#[test]
fn an_old_usage_line_reads_as_named_tiers() {
    let old = r#"{"input":3,"cache_write_5m":17,"cache_write_1h":42,"cache_read":8,"output":5,"thinking":null}"#;
    let usage: Usage = serde_json::from_str(old).unwrap();
    assert_eq!(
        serde_json::to_value(usage).unwrap()["cache_writes"],
        json!({"5m":17,"1h":42})
    );
    assert_eq!(usage.prompt_tokens(), 70);
}

#[test]
fn a_usage_line_with_one_old_field_or_both_forms_is_refused() {
    for writes in [
        json!({"cache_write_5m": 0}),
        json!({"cache_write_1h": 3}),
        json!({"cache_write_5m": 0, "cache_write_1h": 3, "cache_writes": {}}),
        json!({"cache_write_5m": 0, "cache_writes": {}}),
        json!({"cache_write_1h": 0, "cache_writes": {}}),
        json!({"cache_write_1h": null, "cache_writes": {}}),
        json!({"cache_write_5m": 0, "cache_write_1h": 3, "cache_writes": null}),
        json!({"cache_writes": {"2h": 10}}),
        json!({}),
    ] {
        let mut line = json!({"input": 1, "cache_read": 2, "output": 3});
        line.as_object_mut()
            .unwrap()
            .extend(writes.as_object().unwrap().clone());
        assert!(serde_json::from_value::<Usage>(line).is_err(), "{writes}");
    }
}

#[test]
fn a_new_usage_line_has_no_old_fields() {
    let empty = serde_json::to_value(Usage::default()).unwrap();
    assert_eq!(
        empty,
        json!({"input":0,"cache_writes":{},"cache_read":0,"output":0,"thinking":null})
    );
    let mut line = empty;
    line["cache_writes"] = json!({"5m": 1, "1h": 2, "30m": 3, "12h": 4, "auto": 5});
    let usage: Usage = serde_json::from_value(line.clone()).unwrap();
    assert_eq!(serde_json::to_value(usage).unwrap(), line);
    assert_eq!(usage.prompt_tokens(), 15);
}

fn metered_records() -> [LogEvent; 2] {
    let usage = Usage {
        input: 100,
        cache_writes: writes(10, 20),
        cache_read: 30,
        output: 40,
        thinking: Some(5),
    };
    [
        LogEvent::ModelTurn {
            draft: None,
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
            usage,
            cost_usd: Decimal::new(123, 4),
            stop: StopReason::EndTurn,
            duration_ms: 25,
            billing: None,
            compaction: None,
        },
        LogEvent::ProviderError {
            class: ErrorClass::Overloaded,
            attempt: 2,
            model: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6-luna".into(),
            }),
            usage: Some(usage),
            message: Some("busy".into()),
            billing: None,
            compaction: None,
        },
    ]
}

#[test]
fn a_metered_record_is_unchanged() {
    let lines = [
        concat!(
            r#"{"type":"model_turn","model":"gpt-6-luna","request":{"effort":"medium","#,
            r#""cache_intent":"long","cache_tier":"12h","max_tokens":4096,"#,
            r#""prefix":{"sha256":"00ff","len":42},"message_count":1},"#,
            r#""message":{"role":"assistant","content":[]},"usage":{"input":100,"#,
            r#""cache_writes":{"5m":10,"1h":20},"cache_read":30,"output":40,"thinking":5},"#,
            r#""cost_usd":"0.0123","stop":"end_turn","duration_ms":25}"#,
        ),
        concat!(
            r#"{"type":"provider_error","class":"overloaded","attempt":2,"#,
            r#""model":{"provider":"openai","model":"gpt-6-luna"},"usage":{"input":100,"#,
            r#""cache_writes":{"5m":10,"1h":20},"cache_read":30,"output":40,"thinking":5},"#,
            r#""message":"busy"}"#,
        ),
    ];
    for (event, line) in metered_records().into_iter().zip(lines) {
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        assert_eq!(serde_json::from_str::<LogEvent>(line).unwrap(), event);
    }
}

#[test]
fn compaction_endings_omit_only_absent_waits() {
    let endings = [
        json!({"type":"history_replaced","messages":2,"message":{"role":"user","content":[]},"id":7}),
        json!({"type":"compaction_closed","id":7,"disposition":"rejected"}),
    ];
    for mut ending in endings {
        for waited in [None, Some(0), Some(123)] {
            if let Some(ms) = waited {
                ending["join_reason"] = json!("overflow");
                ending["waited_ms"] = json!(ms);
            }
            let event: LogEvent = serde_json::from_value(ending.clone()).unwrap();
            assert_eq!(serde_json::to_value(event).unwrap(), ending);
        }
    }
}

#[test]
fn a_plan_record_writes_its_mark_and_a_null_limit() {
    use fusor_protocol::Billing;

    let [mut turn, mut error] = metered_records();
    let LogEvent::ModelTurn {
        request, billing, ..
    } = &mut turn
    else {
        unreachable!()
    };
    request.max_tokens = None;
    request.cache_tier = CacheTier::Auto;
    *billing = Some(Billing::Plan);
    let LogEvent::ProviderError { billing, .. } = &mut error else {
        unreachable!()
    };
    *billing = Some(Billing::Plan);

    let request = &serde_json::to_value(&turn).unwrap()["request"];
    assert_eq!(request["cache_intent"], "long");
    assert_eq!(request["cache_tier"], "auto");
    assert_eq!(request.get("max_tokens"), Some(&Value::Null));
    for event in [turn, error] {
        let line = serde_json::to_string(&event).unwrap();
        assert!(line.ends_with(r#","billing":"plan"}"#), "{line}");
        assert_eq!(serde_json::from_str::<LogEvent>(&line).unwrap(), event);
    }
}

#[test]
fn a_record_with_no_limit_key_is_refused() {
    let mut turn = serde_json::to_value(&metered_records()[0]).unwrap();
    turn["request"]
        .as_object_mut()
        .unwrap()
        .remove("max_tokens");
    assert!(serde_json::from_value::<LogEvent>(turn.clone()).is_err());
    turn["request"]["max_tokens"] = Value::Null;
    assert!(serde_json::from_value::<LogEvent>(turn).is_ok());
}

fn old_cache_records() -> [(Value, &'static str); 2] {
    [("session_started", "meta"), ("model_turn", "request")].map(|(tag, field)| {
        let event = include_str!("fixtures/log_events.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["type"] == tag)
            .unwrap();
        (event, field)
    })
}

#[test]
fn a_new_record_has_no_cache_ttl() {
    for (mut event, field) in old_cache_records() {
        for (tier, intent) in [("1h", "long"), ("5m", "short")] {
            event[field]["cache_ttl"] = json!(tier);
            let parsed: LogEvent = serde_json::from_value(event.clone()).unwrap();
            let written = serde_json::to_value(&parsed).unwrap();
            assert!(written[field].get("cache_ttl").is_none(), "{field}");
            assert_eq!(written[field]["cache_intent"], intent);
            assert_eq!(written[field]["cache_tier"], tier);
            assert_eq!(serde_json::from_value::<LogEvent>(written).unwrap(), parsed);
        }
    }
}

#[test]
fn a_record_with_cache_ttl_and_a_new_field_is_refused() {
    for (mut event, field) in old_cache_records() {
        event[field].as_object_mut().unwrap().remove("cache_ttl");
        for cache in [
            json!({"cache_ttl":"5m","cache_intent":"short"}),
            json!({"cache_ttl":"1h","cache_tier":"1h"}),
            json!({"cache_ttl":"1h","cache_intent":"long","cache_tier":"1h"}),
            json!({"cache_ttl":"1h","cache_intent":null}),
            json!({"cache_ttl":"5m","cache_tier":null}),
            json!({"cache_ttl":null,"cache_intent":"short","cache_tier":"5m"}),
            // Missing or incomplete forms are corrupt too.
            json!({}),
            json!({"cache_ttl":"12h"}),
            json!({"cache_intent":"short"}),
            json!({"cache_tier":"1h"}),
            json!({"cache_intent":"short","cache_tier":"2h"}),
        ] {
            let mut bad = event.clone();
            bad[field]
                .as_object_mut()
                .unwrap()
                .extend(cache.as_object().unwrap().clone());
            assert!(
                serde_json::from_value::<LogEvent>(bad).is_err(),
                "{field}: {cache}"
            );
        }
    }
}

#[test]
fn a_record_whose_intent_and_tier_disagree_is_refused() {
    for (mut event, field) in old_cache_records() {
        event[field].as_object_mut().unwrap().remove("cache_ttl");
        for (intent, wrong_tiers) in [("short", ["1h", "12h"]), ("long", ["5m", "30m"])] {
            event[field]["cache_intent"] = json!(intent);
            for tier in wrong_tiers {
                event[field]["cache_tier"] = json!(tier);
                assert!(
                    serde_json::from_value::<LogEvent>(event.clone()).is_err(),
                    "{field}: {intent} with {tier}"
                );
            }
            event[field]["cache_tier"] = json!("auto");
            serde_json::from_value::<LogEvent>(event.clone()).unwrap();
        }
    }
}

#[test]
fn assistant_turn_round_trips_byte_equal() {
    // Fixture: an Opus 5.5 assistant message with an empty-text thinking block and signature,
    // a text block, a tool_use block and an unknown block type {"type":"future_block","z":1,"a":2}.
    // The fixture is minified JSON on one line, keys in the API's order.
    let raw = include_str!("fixtures/assistant_turn.json").trim_end();
    let msg: Message = serde_json::from_str(raw).unwrap();
    assert_eq!(serde_json::to_string(&msg).unwrap(), raw);
    assert_eq!(msg.role, Role::Assistant);
    assert!(
        matches!(&msg.content[0], ContentBlock::Thinking { thinking, signature, extra }
        if thinking.is_empty() && !signature.is_empty() && extra.is_empty())
    );
    assert!(matches!(&msg.content[1], ContentBlock::Text { .. }));
    assert!(matches!(&msg.content[2], ContentBlock::ToolUse { name, .. } if name == "Read"));
    assert!(matches!(msg.content.last(), Some(ContentBlock::Raw(_))));
}

fn writes(five: u64, hour: u64) -> CacheWrites {
    let mut writes = CacheWrites::default();
    writes.add(CacheTier::M5, five);
    writes.add(CacheTier::H1, hour);
    writes
}

#[test]
fn usage_prompt_tokens_sums_all_input_kinds() {
    let u = Usage {
        input: 10,
        cache_writes: writes(20, 30),
        cache_read: 40,
        output: 5,
        thinking: None,
    };
    assert_eq!(u.prompt_tokens(), 100);
}

#[test]
fn usage_prompt_tokens_saturates_instead_of_overflowing() {
    let u = Usage {
        input: u64::MAX,
        cache_writes: writes(u64::MAX, u64::MAX),
        cache_read: u64::MAX,
        output: 0,
        thinking: None,
    };
    assert_eq!(u.prompt_tokens(), u64::MAX);
    let one_over = Usage {
        input: u64::MAX,
        cache_read: 1,
        ..Usage::default()
    };
    assert_eq!(one_over.prompt_tokens(), u64::MAX);
}

#[test]
fn usage_add_saturates_every_field() {
    let max = Usage {
        input: u64::MAX,
        cache_writes: writes(u64::MAX, u64::MAX),
        cache_read: u64::MAX,
        output: u64::MAX,
        thinking: Some(u64::MAX),
    };
    let mut a = max;
    a.add(&Usage {
        input: 1,
        cache_writes: writes(1, 1),
        cache_read: 1,
        output: 1,
        thinking: Some(1),
    });
    assert_eq!(a, max);
    let mut b = max;
    b.add(&max);
    assert_eq!(b, max);
}

#[test]
fn usage_add_sums_every_field() {
    let mut a = Usage {
        input: 1,
        cache_writes: writes(2, 3),
        cache_read: 4,
        output: 5,
        thinking: None,
    };
    let b = Usage {
        input: 10,
        cache_writes: writes(20, 30),
        cache_read: 40,
        output: 50,
        thinking: Some(7),
    };
    a.add(&b);
    assert_eq!(
        a,
        Usage {
            input: 11,
            cache_writes: writes(22, 33),
            cache_read: 44,
            output: 55,
            thinking: Some(7),
        }
    );
    a.add(&Usage::default());
    assert_eq!(a.thinking, Some(7));
}

#[test]
fn tool_use_with_extra_field_parses_typed_and_keeps_it() {
    let raw = r#"{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"/a"},"caller":{"type":"direct"}}"#;
    let block: ContentBlock = serde_json::from_str(raw).unwrap();
    let ContentBlock::ToolUse {
        id,
        name,
        input,
        extra,
    } = &block
    else {
        panic!("expected ToolUse, got {block:?}");
    };
    assert_eq!(id, "toolu_1");
    assert_eq!(name, "Read");
    assert_eq!(input, &json!({"file_path":"/a"}));
    assert_eq!(extra.len(), 1);
    assert_eq!(extra["caller"], json!({"type":"direct"}));
    assert_eq!(serde_json::to_string(&block).unwrap(), raw);
}

#[test]
fn text_with_citations_parses_typed_and_keeps_them() {
    let raw =
        r#"{"type":"text","text":"hi","citations":[{"type":"char_location","cited_text":"x"}]}"#;
    let block: ContentBlock = serde_json::from_str(raw).unwrap();
    assert!(
        matches!(&block, ContentBlock::Text { text, extra } if text == "hi" && extra.contains_key("citations"))
    );
    assert_eq!(serde_json::to_string(&block).unwrap(), raw);
}

#[test]
fn redacted_thinking_and_tool_result_round_trip() {
    for raw in [
        r#"{"type":"redacted_thinking","data":"EmwKAhgBEgy3va3pzix"}"#,
        r#"{"type":"tool_result","tool_use_id":"toolu_1","content":"ok","is_error":false}"#,
    ] {
        let block: ContentBlock = serde_json::from_str(raw).unwrap();
        assert!(
            !matches!(block, ContentBlock::Raw(_)),
            "{raw} parsed as Raw"
        );
        assert_eq!(serde_json::to_string(&block).unwrap(), raw);
    }
}

#[test]
fn tool_use_input_keeps_key_order() {
    let block = ContentBlock::ToolUse {
        id: "toolu_1".into(),
        name: "Edit".into(),
        input: serde_json::from_str(r#"{"z":1,"a":2,"m":3}"#).unwrap(),
        extra: Map::new(),
    };
    assert_eq!(
        serde_json::to_string(&block).unwrap(),
        r#"{"type":"tool_use","id":"toolu_1","name":"Edit","input":{"z":1,"a":2,"m":3}}"#
    );
}

#[test]
fn stop_reason_maps_api_strings() {
    let cases = [
        ("end_turn", StopReason::EndTurn),
        ("tool_use", StopReason::ToolUse),
        ("max_tokens", StopReason::MaxTokens),
        ("refusal", StopReason::Refusal),
        ("pause_turn", StopReason::PauseTurn),
        ("stop_sequence", StopReason::Other("stop_sequence".into())),
    ];
    for (s, want) in cases {
        let got: StopReason = serde_json::from_value(json!(s)).unwrap();
        assert_eq!(got, want);
        assert_eq!(serde_json::to_value(&got).unwrap(), json!(s));
    }
}

#[test]
fn effort_serializes_lowercase_with_xhigh() {
    let all = [
        (Effort::Low, "low"),
        (Effort::Medium, "medium"),
        (Effort::High, "high"),
        (Effort::XHigh, "xhigh"),
        (Effort::Max, "max"),
    ];
    for (e, s) in all {
        assert_eq!(serde_json::to_value(e).unwrap(), json!(s));
        assert_eq!(serde_json::from_value::<Effort>(json!(s)).unwrap(), e);
    }
}

#[test]
fn blob_ref_displays_as_fusor_uri() {
    let b = BlobRef {
        sha256: "ab12".into(),
        len: 3,
    };
    assert_eq!(b.to_string(), "fusor://blob/ab12");
}

#[test]
fn golden_session_start_and_metadata() {
    let original = include_str!("fixtures/log_events.jsonl")
        .lines()
        .next()
        .unwrap();
    let LogEvent::SessionStarted { mut meta } = serde_json::from_str(original).unwrap() else {
        panic!("expected a session start")
    };
    meta.created_at = "2026-11-09T12:00:00.5Z".parse().unwrap();
    assert_eq!(
        serde_json::to_string(&meta).unwrap(),
        r#"{"created_at":"2026-11-09T12:00:00.500Z","cwd":"/repo","project_root":"/repo","model":{"provider":"anthropic","model":"claude-opus-5-5"},"effort":"medium","cache_intent":"long","cache_tier":"1h","unattended":true,"fusor_version":"0.0.1","parent":{"session":"0190c3a2-7b1e-7c00-9f3c-9f3c2a71d0e4","task":"t2","attempt":1},"role":"sidekick","approve_exec_config":false}"#
    );
    let event = LogEvent::SessionStarted { meta };
    assert_eq!(
        serde_json::to_string(&event).unwrap(),
        r#"{"type":"session_started","meta":{"created_at":"2026-11-09T12:00:00.500Z","cwd":"/repo","project_root":"/repo","model":{"provider":"anthropic","model":"claude-opus-5-5"},"effort":"medium","cache_intent":"long","cache_tier":"1h","unattended":true,"fusor_version":"0.0.1","parent":{"session":"0190c3a2-7b1e-7c00-9f3c-9f3c2a71d0e4","task":"t2","attempt":1},"role":"sidekick","approve_exec_config":false}}"#
    );
}

#[test]
fn log_events_match_golden_lines() {
    use fusor_protocol::Access;
    use fusor_protocol::critic::{
        Call, CommandStatus, Depth, Finding, Limits, Outcome, Ran, Request, RoundKey, Severity,
        Work,
    };
    use fusor_protocol::journal::LandingId;
    use fusor_protocol::task::GitSha;

    let model = ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-opus-5-5".into(),
    };
    let critic = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6.3-astra".into(),
    };
    let work = Work::Request { seq: 1, block: 0 };
    let prefix = BlobRef {
        sha256: "00ff".into(),
        len: 42,
    };
    let mut caller = Map::new();
    caller.insert("caller".into(), json!({"type":"direct"}));
    let expected = vec![
        LogEvent::SessionStarted {
            meta: SessionMeta {
                created_at: "2026-11-09T12:00:00Z".parse().unwrap(),
                cwd: "/repo".into(),
                project_root: "/repo".into(),
                model,
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::H1,
                unattended: true,
                fusor_version: "0.0.1".into(),
                parent: Some(ParentRef {
                    session: "0190c3a2-7b1e-7c00-9f3c-9f3c2a71d0e4".into(),
                    task: TaskId(2),
                    attempt: 1,
                }),
                role: AgentRole::Sidekick,
                approve_exec_config: false,
            },
        },
        LogEvent::HistoryMessage {
            review: None,
            skill_catalog: None,
            message: Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "go".into(),
                    extra: Map::new(),
                }],
            },
            instructions: None,
            typed: None,
        },
        LogEvent::HistoryMessage {
            review: None,
            skill_catalog: None,
            message: Message {
                role: Role::System,
                content: vec![ContentBlock::Text {
                    text: "<instructions path=\"/repo/sub/CLAUDE.md\">\nUse tabs\n</instructions>"
                        .into(),
                    extra: Map::new(),
                }],
            },
            instructions: Some(vec![InstructionPlacement {
                block: 0,
                paths: vec!["/repo/sub/CLAUDE.md".into()],
                skill: None,
            }]),
            typed: None,
        },
        LogEvent::ModelTurn {
            draft: None,
            model: "claude-opus-5-5".into(),
            request: RequestMeta {
                effort: Effort::XHigh,
                cache_intent: CacheIntent::Short,
                cache_tier: CacheTier::M5,
                max_tokens: Some(64000),
                prefix: prefix.clone(),
                message_count: 1,
            },
            message: Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: String::new(),
                        signature: "sig".into(),
                        extra: Map::new(),
                    },
                    ContentBlock::ToolUse {
                        id: "toolu_1".into(),
                        name: "Bash".into(),
                        input: json!({"command":"ls"}),
                        extra: caller,
                    },
                    ContentBlock::Raw(json!({"type":"future_block","b":1})),
                ],
            },
            usage: Usage {
                input: 10,
                cache_writes: writes(0, 20),
                cache_read: 30,
                output: 5,
                thinking: None,
            },
            cost_usd: Decimal::new(1234, 4),
            stop: StopReason::ToolUse,
            duration_ms: 900,
            billing: None,
            compaction: None,
        },
        LogEvent::ToolCall {
            id: "toolu_1".into(),
            name: "Bash".into(),
            input: json!({"command":"ls"}),
            decision: Decision::Ask {
                reason: "shell".into(),
                class: AskClass::Reviewable,
            },
        },
        LogEvent::ToolResult {
            id: "toolu_1".into(),
            content: "a\nb".into(),
            pointer: Some(prefix),
            pointer_source: None,
            skill_activation: None,
            is_error: false,
            duration_ms: 12,
        },
        LogEvent::ProviderError {
            class: ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            },
            attempt: 2,
            model: None,
            usage: None,
            message: None,
            billing: None,
            compaction: None,
        },
        LogEvent::ProviderError {
            class: ErrorClass::Dropped,
            attempt: 1,
            model: None,
            usage: Some(Usage {
                input: 12,
                cache_writes: writes(0, 1800),
                cache_read: 40000,
                output: 7,
                thinking: None,
            }),
            message: None,
            billing: None,
            compaction: None,
        },
        LogEvent::ProviderError {
            class: ErrorClass::Invalid,
            attempt: 1,
            model: None,
            usage: None,
            message: Some("the request was not sent: it held the value of MY_TOKEN".into()),
            billing: None,
            compaction: None,
        },
        LogEvent::SessionEnded {
            outcome: SessionOutcome::Paused {
                class: ErrorClass::SpendCap,
            },
        },
        LogEvent::SessionEnded {
            outcome: SessionOutcome::Failed {
                class: ErrorClass::Auth,
            },
        },
        LogEvent::SessionResumed {
            model: ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-5.5".into(),
            },
            fusor_version: "0.0.1".into(),
        },
        LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            from: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-5.5".into(),
            }),
            to: ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6-luna".into(),
            },
            fusion: Some("luna+sonnet".into()),
            profile: Some("work".into()),
            prompt_tokens: 42_000,
            estimate_usd: Some(Decimal::new(42, 2)),
            confirmed: true,
        },
        LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6-luna".into(),
            }),
            unavailable: false,
            at_start: false,
        },
        LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from: Some(ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6-luna".into(),
            }),
            unavailable: true,
            at_start: false,
        },
        LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from: None,
            unavailable: false,
            at_start: true,
        },
        LogEvent::CriticChanged {
            choice: "auto".into(),
            source: "--critic-model".into(),
            model: Some(critic.clone()),
            depth: Depth::Diff,
            destination: Some("OpenAI".into()),
            payer: Some(Access::Metered),
        },
        LogEvent::CriticStarted {
            work,
            baseline: Some(GitSha::parse(&"a".repeat(40)).unwrap()),
            checkpoint: Some(BlobRef {
                sha256: "11aa".into(),
                len: 100,
            }),
            rounds: 2,
        },
        LogEvent::CriticRequested {
            request: Box::new(Request {
                key: RoundKey {
                    lead_session: "0190c3a2-7b1e-7c00-9f3c-9f3c2a71d0e4".into(),
                    work,
                    round: 1,
                },
                attempt: 1,
                revision: Some(GitSha::parse(&"b".repeat(40)).unwrap()),
                depth: Depth::Diff,
                limits: Limits {
                    max_tokens: Some(1024),
                    ..Limits::default()
                },
                context_percent: 75,
                window: 128_000,
                effort: Effort::High,
                model: critic,
                route: "openai".into(),
                access: Access::Metered,
                omissions: "1 file withheld.".into(),
                partial: true,
                instructions: BlobRef {
                    sha256: "22bb".into(),
                    len: 30,
                },
                message: BlobRef {
                    sha256: "33cc".into(),
                    len: 400,
                },
                content_sha256: "44dd".into(),
                evidence_sha256: "55ee".into(),
                checks: ["66ff".to_owned()].into(),
            }),
        },
        LogEvent::CriticFinished {
            request: 15,
            usage: Some(Usage {
                input: 100,
                output: 20,
                ..Usage::default()
            }),
            cost_usd: Some(Decimal::new(4, 2)),
            billing: None,
            duration_ms: 123,
            outcome: Outcome::Findings(vec![Finding {
                path: "a.rs".into(),
                line: 7,
                severity: Severity::Major,
                problem: "Missing bounds check.".into(),
            }]),
            closed: true,
        },
        LogEvent::HistoryMessage {
            message: Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "Review".into(),
                    extra: Map::new(),
                }],
            },
            review: Some(15),
            skill_catalog: None,
            instructions: None,
            typed: Some(vec![]),
        },
        LogEvent::CriticFixed {
            request: 15,
            findings: vec![1],
        },
        LogEvent::CriticCall {
            id: "toolu_1".into(),
            call: Call::Command(Ran {
                status: CommandStatus::Exit(1),
                cwd: "/work/project".into(),
                task: Some(TaskId(1)),
                unmatched: vec![TaskId(2)],
                writes: true,
                landed: Some((LandingId(1), 2)),
            }),
        },
        LogEvent::CriticCall {
            id: "toolu_2".into(),
            call: Call::Edited(None),
        },
        LogEvent::CriticSkipped {
            work: Work::Task(TaskId(2)),
            reason: "empty diff".into(),
        },
    ];
    let lines: Vec<&str> = include_str!("fixtures/log_events.jsonl").lines().collect();
    assert_eq!(lines.len(), expected.len());
    for (line, want) in lines.into_iter().zip(expected) {
        let got: LogEvent = serde_json::from_str(line).unwrap();
        assert_eq!(got, want, "{line}");
        // The older golden lines predate named tiers. Only cache fields change on output.
        let current = line
            .replace(
                r#""cache_ttl":"5m""#,
                r#""cache_intent":"short","cache_tier":"5m""#,
            )
            .replace(
                r#""cache_ttl":"1h""#,
                r#""cache_intent":"long","cache_tier":"1h""#,
            )
            .replace(
                r#""cache_write_5m":0,"cache_write_1h":20,"#,
                r#""cache_writes":{"1h":20},"#,
            )
            .replace(
                r#""cache_write_5m":0,"cache_write_1h":1800,"#,
                r#""cache_writes":{"1h":1800},"#,
            );
        assert_eq!(serde_json::to_string(&got).unwrap(), current);
    }
}

#[test]
fn critic_events_read_without_optional_fields() {
    use fusor_protocol::critic::Depth;

    let without = |kind: &str, keys: &[&str]| {
        let mut row = include_str!("fixtures/log_events.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|row| row["type"] == kind)
            .unwrap();
        for key in keys {
            row.as_object_mut().unwrap().remove(*key);
        }
        serde_json::from_value::<LogEvent>(row).unwrap()
    };
    assert!(matches!(
        without(
            "critic_changed",
            &["model", "depth", "destination", "payer"]
        ),
        LogEvent::CriticChanged {
            model: None,
            depth: Depth::Context,
            destination: None,
            payer: None,
            ..
        }
    ));
    assert!(matches!(
        without("critic_started", &["baseline", "checkpoint"]),
        LogEvent::CriticStarted {
            baseline: None,
            checkpoint: None,
            ..
        }
    ));
    assert!(matches!(
        without("critic_requested", &["revision"]),
        LogEvent::CriticRequested {request} if request.revision.is_none()
    ));
    assert!(matches!(
        without("critic_finished", &["usage", "cost_usd", "billing"]),
        LogEvent::CriticFinished {
            usage: None,
            cost_usd: None,
            billing: None,
            ..
        }
    ));
}

#[test]
fn a_model_switch_record_reads_without_its_optional_fields() {
    let line = r#"{"type":"model_switch","role":"sidekick","to":{"provider":"openai","model":"gpt-6-luna"},"prompt_tokens":0}"#;
    let event: LogEvent = serde_json::from_str(line).unwrap();
    assert_eq!(
        event,
        LogEvent::ModelSwitch {
            role: AgentRole::Sidekick,
            from: None,
            to: ModelRef {
                provider: ProviderId::OpenAi,
                model: "gpt-6-luna".into(),
            },
            fusion: None,
            profile: None,
            prompt_tokens: 0,
            estimate_usd: None,
            confirmed: false,
        }
    );
    let wire = serde_json::to_value(event).unwrap();
    for key in ["from", "fusion", "profile", "estimate_usd"] {
        assert!(wire.get(key).is_none());
    }
}

#[test]
fn a_requested_compaction_serializes_as_requested() {
    let reason = CompactionReason::Requested;
    assert_eq!(serde_json::to_value(reason).unwrap(), json!("requested"));
    assert_eq!(
        serde_json::from_value::<CompactionReason>(json!("requested")).unwrap(),
        reason
    );
}

#[test]
fn the_two_plan_classes_have_snake_case_names() {
    for (class, name) in [
        (ErrorClass::SignInEnded, "sign_in_ended"),
        (ErrorClass::PlanLimit, "plan_limit"),
    ] {
        let value = serde_json::to_value(&class).unwrap();
        assert_eq!(value, name);
        assert_eq!(serde_json::from_value::<ErrorClass>(value).unwrap(), class);
        let event = LogEvent::ProviderError {
            class,
            attempt: 1,
            model: None,
            usage: None,
            message: None,
            billing: None,
            compaction: None,
        };
        let bytes = serde_json::to_vec(&event).unwrap();
        assert_eq!(serde_json::from_slice::<LogEvent>(&bytes).unwrap(), event);
    }
}

/// The two optional fields the resume fixes and the failed-attempt fix added: written when
/// set, read back as written, and absent from the golden lines (older logs) as `None`.
#[test]
fn failed_attempt_model_and_pointer_source_round_trip() {
    let lines = [
        r#"{"type":"provider_error","class":"dropped","attempt":1,"model":{"provider":"anthropic","model":"claude-sonnet-5-5"},"usage":{"input":12,"cache_write_5m":0,"cache_write_1h":0,"cache_read":0,"output":0,"thinking":null}}"#,
        r#"{"type":"tool_result","id":"toolu_1","content":"x","pointer":{"sha256":"00ff","len":42},"pointer_source":"WebFetch","is_error":false,"duration_ms":1}"#,
    ];
    let expected = [
        LogEvent::ProviderError {
            class: ErrorClass::Dropped,
            attempt: 1,
            model: Some(ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-sonnet-5-5".into(),
            }),
            usage: Some(Usage {
                input: 12,
                ..Usage::default()
            }),
            message: None,
            billing: None,
            compaction: None,
        },
        LogEvent::ToolResult {
            id: "toolu_1".into(),
            content: "x".into(),
            pointer: Some(BlobRef {
                sha256: "00ff".into(),
                len: 42,
            }),
            pointer_source: Some("WebFetch".into()),
            skill_activation: None,
            is_error: false,
            duration_ms: 1,
        },
    ];
    for (line, want) in lines.into_iter().zip(expected) {
        let got: LogEvent = serde_json::from_str(line).unwrap();
        assert_eq!(got, want, "{line}");
        let current = line.replace(
            r#""cache_write_5m":0,"cache_write_1h":0,"#,
            r#""cache_writes":{},"#,
        );
        assert_eq!(serde_json::to_string(&got).unwrap(), current);
    }
}

#[test]
fn ask_without_class_parses_as_person() {
    // A tool call as M0 and plan 1 logged it, before asks had a class.
    let line = r#"{"type":"tool_call","id":"toolu_1","name":"Bash","input":{"command":"ls"},"decision":{"ask":{"reason":"shell"}}}"#;
    let got: LogEvent = serde_json::from_str(line).unwrap();
    let LogEvent::ToolCall { decision, .. } = got else {
        panic!("{got:?}");
    };
    assert_eq!(
        decision,
        Decision::Ask {
            reason: "shell".into(),
            class: AskClass::Person,
        }
    );
    // The bare decision too, and the class written now reads back.
    let bare: Decision = serde_json::from_str(r#"{"ask":{"reason":"r"}}"#).unwrap();
    assert!(matches!(
        bare,
        Decision::Ask {
            class: AskClass::Person,
            ..
        }
    ));
    assert_eq!(AskClass::default(), AskClass::Person);
    for class in [AskClass::Reviewable, AskClass::Person] {
        let d = Decision::Ask {
            reason: "r".into(),
            class,
        };
        let text = serde_json::to_string(&d).unwrap();
        assert_eq!(
            serde_json::from_str::<Decision>(&text).unwrap(),
            d,
            "{text}"
        );
    }
    assert_eq!(
        serde_json::to_value(AskClass::Reviewable).unwrap(),
        json!("reviewable")
    );
}

#[test]
fn cache_intent_serializes_as_short_or_long() {
    assert_eq!(
        serde_json::to_value(CacheIntent::Short).unwrap(),
        json!("short")
    );
    assert_eq!(
        serde_json::to_value(CacheIntent::Long).unwrap(),
        json!("long")
    );
}

#[test]
fn tool_use_in_other_key_order_parses_typed_and_keeps_every_field() {
    let raw = r#"{"type":"tool_use","name":"Read","id":"toolu_1","zeta":true,"input":{"b":1,"a":2},"alpha":0}"#;
    let block: ContentBlock = serde_json::from_str(raw).unwrap();
    let ContentBlock::ToolUse {
        id,
        name,
        input,
        extra,
    } = &block
    else {
        panic!("expected ToolUse, got {block:?}");
    };
    assert_eq!((id.as_str(), name.as_str()), ("toolu_1", "Read"));
    assert_eq!(input, &json!({"b":1,"a":2}));
    // Unmodelled fields keep their received order.
    assert_eq!(extra.keys().collect::<Vec<_>>(), ["zeta", "alpha"]);
    // Modelled keys are normalised to the API's order; every field and value survives.
    let out = serde_json::to_string(&block).unwrap();
    assert_eq!(
        out,
        r#"{"type":"tool_use","id":"toolu_1","name":"Read","input":{"b":1,"a":2},"zeta":true,"alpha":0}"#
    );
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        serde_json::from_str::<Value>(raw).unwrap()
    );
}

#[test]
fn non_object_block_reads_as_raw() {
    for raw in [r#""text""#, "5", "null", r#"[1,2]"#] {
        let block: ContentBlock = serde_json::from_str(raw).unwrap();
        assert!(matches!(block, ContentBlock::Raw(_)), "{raw}");
        assert_eq!(serde_json::to_string(&block).unwrap(), raw);
    }
}

#[test]
fn object_without_string_type_is_an_error() {
    for raw in ["{}", r#"{"type":5}"#, r#"{"text":"hi"}"#] {
        assert!(serde_json::from_str::<ContentBlock>(raw).is_err(), "{raw}");
    }
}

#[test]
fn the_plan_access_entries_have_stable_names() {
    use fusor_protocol::journal::{JournalEntry, PlanAnswer, PlanCause};

    let cause = PlanCause::PlanLimit;
    let stop = JournalEntry::PlanAccessStopped {
        cause,
        tasks: vec![TaskId(3)],
    };
    let line = r#"{"type":"plan_access_stopped","cause":"plan_limit","tasks":["t3"]}"#;
    assert_eq!(serde_json::to_string(&stop).unwrap(), line);
    assert_eq!(serde_json::from_str::<JournalEntry>(line).unwrap(), stop);
    assert_eq!(
        serde_json::from_str::<JournalEntry>(
            r#"{"type":"plan_access_stopped","cause":"sign_in_ended"}"#
        )
        .unwrap(),
        JournalEntry::PlanAccessStopped {
            cause: PlanCause::SignInEnded,
            tasks: vec![]
        }
    );
    for (answer, name) in [
        (PlanAnswer::NotNow, "not_now"),
        (PlanAnswer::TryAgain, "try_again"),
        (PlanAnswer::UseKey, "use_key"),
    ] {
        let entry = JournalEntry::PlanAccessAnswer { cause, answer };
        let line =
            format!(r#"{{"type":"plan_access_answer","cause":"plan_limit","answer":"{name}"}}"#);
        assert_eq!(serde_json::to_string(&entry).unwrap(), line);
        assert_eq!(serde_json::from_str::<JournalEntry>(&line).unwrap(), entry);
    }
    assert_eq!(PlanCause::of(&ErrorClass::PlanLimit), Some(cause));
    assert_eq!(
        PlanCause::of(&ErrorClass::SignInEnded),
        Some(PlanCause::SignInEnded)
    );
    for class in [
        ErrorClass::RateLimited { retry_after: None },
        ErrorClass::CreditsExhausted,
        ErrorClass::Auth,
    ] {
        assert_eq!(PlanCause::of(&class), None);
    }
}

#[test]
fn journal_fixture_round_trips_every_variant() {
    use fusor_protocol::journal::JournalEntry;
    // Exhaustive, so a new variant fails to compile until the fixture covers it.
    fn name(e: &JournalEntry) -> &'static str {
        match e {
            JournalEntry::SnapshotProgress { .. } => "snapshot_progress",
            JournalEntry::CopyUnavailable { .. } => "copy_unavailable",
            JournalEntry::ScoutInit { .. } => "scout_init",
            JournalEntry::ScoutChecked { .. } => "scout_checked",
            JournalEntry::SessionInit { .. } => "session_init",
            JournalEntry::HumanMessage { .. } => "human_message",
            JournalEntry::Plan { .. } => "plan",
            JournalEntry::Snapshot { .. } => "snapshot",
            JournalEntry::TaskClaimed { .. } => "task_claimed",
            JournalEntry::TaskMoved { .. } => "task_moved",
            JournalEntry::CriticPending { .. } => "critic_pending",
            JournalEntry::TakeoverReview { .. } => "takeover_review",
            JournalEntry::TaskResult { .. } => "task_result",
            JournalEntry::StepSpend { .. } => "step_spend",
            JournalEntry::StepRaised { .. } => "step_raised",
            JournalEntry::Approval { .. } => "approval",
            JournalEntry::GateOverride { .. } => "gate_override",
            JournalEntry::SampleDraw { .. } => "sample_draw",
            JournalEntry::MergeIntent { .. } => "merge_intent",
            JournalEntry::Merged { .. } => "merged",
            JournalEntry::GateRun { .. } => "gate_run",
            JournalEntry::BlobLabelled { .. } => "blob_labelled",
            JournalEntry::FinalGates { .. } => "final_gates",
            JournalEntry::SyncSkipped { .. } => "sync_skipped",
            JournalEntry::LandingQueued { .. } => "landing_queued",
            JournalEntry::LandingIntent { .. } => "landing_intent",
            JournalEntry::Landed { .. } => "landed",
            JournalEntry::LandingHeld { .. } => "landing_held",
            JournalEntry::LandingReverted { .. } => "landing_reverted",
            JournalEntry::RevertAbandoned { .. } => "revert_abandoned",
            JournalEntry::LandingApproved { .. } => "landing_approved",
            JournalEntry::ReconcileStarted => "reconcile_started",
            JournalEntry::ProcessLeftover { .. } => "process_leftover",
            JournalEntry::Parked { .. } => "parked",
            JournalEntry::Reconciled { .. } => "reconciled",
            JournalEntry::SupervisorStopped { .. } => "supervisor_stopped",
            JournalEntry::TaskRestarted { .. } => "task_restarted",
            JournalEntry::PolicyRebuilt { .. } => "policy_rebuilt",
            JournalEntry::Cancelled { .. } => "cancelled",
            JournalEntry::MarkCreated { .. } => "mark_created",
            JournalEntry::GateCleanupFailed { .. } => "gate_cleanup_failed",
            JournalEntry::FinalRefused { .. } => "final_refused",
            JournalEntry::RouterOverride { .. } => "router_override",
            JournalEntry::ModeChanged { .. } => "mode_changed",
            JournalEntry::FolderFiles { .. } => "folder_files",
            JournalEntry::PlanAccessStopped { .. } => "plan_access_stopped",
            JournalEntry::PlanAccessAnswer { .. } => "plan_access_answer",
        }
    }
    const ALL: [&str; 46] = [
        "snapshot_progress",
        "copy_unavailable",
        "scout_init",
        "scout_checked",
        "session_init",
        "human_message",
        "plan",
        "snapshot",
        "task_claimed",
        "task_moved",
        "critic_pending",
        "takeover_review",
        "task_result",
        "step_spend",
        "step_raised",
        "approval",
        "gate_override",
        "sample_draw",
        "merge_intent",
        "merged",
        "gate_run",
        "blob_labelled",
        "final_gates",
        "sync_skipped",
        "landing_queued",
        "landing_intent",
        "landed",
        "landing_held",
        "landing_reverted",
        "revert_abandoned",
        "landing_approved",
        "reconcile_started",
        "process_leftover",
        "parked",
        "reconciled",
        "supervisor_stopped",
        "task_restarted",
        "policy_rebuilt",
        "cancelled",
        "mark_created",
        "gate_cleanup_failed",
        "final_refused",
        "router_override",
        "mode_changed",
        "plan_access_stopped",
        "plan_access_answer",
    ];
    let mut seen = std::collections::BTreeSet::new();
    for line in include_str!("fixtures/journal.jsonl").lines() {
        let entry: JournalEntry =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        assert_eq!(serde_json::to_string(&entry).unwrap(), line);
        let tag = name(&entry);
        assert_eq!(
            serde_json::from_str::<Value>(line).unwrap()["type"],
            json!(tag)
        );
        seen.insert(tag);
    }
    let missing: Vec<&str> = ALL.into_iter().filter(|n| !seen.contains(n)).collect();
    assert!(missing.is_empty(), "fixture lacks {missing:?}");
}

#[test]
fn a_plain_blob_requires_an_explicit_null_source() {
    use fusor_protocol::journal::JournalEntry;
    let mut line = json!({
        "type": "blob_labelled",
        "blob": {"sha256": "a".repeat(64), "len": 123}
    });
    assert!(serde_json::from_value::<JournalEntry>(line.clone()).is_err());
    line["source"] = Value::Null;
    let entry: JournalEntry = serde_json::from_value(line.clone()).unwrap();
    assert_eq!(serde_json::to_value(entry).unwrap(), line);
}

#[test]
fn m0_session_meta_still_parses() {
    let meta: SessionMeta = serde_json::from_str(include_str!("fixtures/m0_meta.json")).unwrap();
    assert_eq!(meta.parent, None);
    assert_eq!(meta.role, AgentRole::Lead);
    assert!(!meta.approve_exec_config);
}

#[test]
fn m1_session_init_without_approve_flag_parses() {
    use fusor_protocol::journal::JournalEntry;
    let sha = "a".repeat(40);
    let line = json!({
        "type": "session_init",
        "repo": "/repo",
        "harness_repo": "/home/u/.fusor/repos/r1",
        "integration_ref": "refs/fusor/integration/s",
        "base": sha,
        "branch": {"branch": "main"},
        "attended": true,
        "land": "attended",
        "policy_hashes": {}
    });
    let entry: JournalEntry = serde_json::from_value(line).unwrap();
    assert!(matches!(
        entry,
        JournalEntry::SessionInit {
            approve_exec_config: false,
            attended: true,
            ..
        }
    ));
}

#[test]
fn session_outcome_reported_serializes_snake_case() {
    assert_eq!(
        serde_json::to_value(SessionOutcome::Reported).unwrap(),
        json!("reported")
    );
}

#[test]
fn old_journal_lines_without_defaulted_fields_still_read() {
    use fusor_protocol::journal::{HoldReason, JournalEntry};
    let sha = "c".repeat(40);
    let reverted: JournalEntry =
        serde_json::from_value(json!({"type":"landing_reverted","landing":"L1","superseding":sha}))
            .unwrap();
    assert!(
        matches!(reverted, JournalEntry::LandingReverted { unrestored, .. } if unrestored.is_empty())
    );

    for reason in [
        json!({"tree_moved":{"paths":["a"]}}),
        json!({"branch_changed":{}}),
    ] {
        let held: JournalEntry =
            serde_json::from_value(json!({"type":"landing_held","landing":"L1","reason":reason}))
                .unwrap();
        let JournalEntry::LandingHeld { reason, .. } = held else {
            panic!("{held:?}")
        };
        match reason {
            HoldReason::TreeMoved { landed_paths, .. }
            | HoldReason::BranchChanged { landed_paths } => assert!(landed_paths.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    let approval: JournalEntry = serde_json::from_value(json!({
        "type":"approval","task":"t1","command":"merge t1",
        "answer":{"answer":"yes","source":"user"}
    }))
    .unwrap();
    assert!(matches!(
        approval,
        JournalEntry::Approval { exec_key: None, .. }
    ));
}

/// `MarkCreated.cgroup` (Ruling S26): absent in a journal written before, or for a mark
/// without a cgroup, and left out when it is `None`; a journalled one round-trips.
#[test]
fn mark_created_cgroup_is_optional_and_round_trips() {
    use fusor_protocol::journal::JournalEntry;
    let old: JournalEntry = serde_json::from_value(json!({
        "type":"mark_created","mark":"s/t1","dev":1,"ino":2,"born":[3,4]
    }))
    .unwrap();
    assert!(matches!(
        old,
        JournalEntry::MarkCreated { cgroup: None, .. }
    ));
    assert!(serde_json::to_value(&old).unwrap().get("cgroup").is_none());
    let with = JournalEntry::MarkCreated {
        mark: "s/t1".into(),
        dev: 1,
        ino: 2,
        born: Some((3, 4)),
        cgroup: Some("/sys/fs/cgroup/a/fusor-s-t1".into()),
    };
    let v = serde_json::to_value(&with).unwrap();
    assert_eq!(v["cgroup"], json!("/sys/fs/cgroup/a/fusor-s-t1"));
    assert_eq!(serde_json::from_value::<JournalEntry>(v).unwrap(), with);
}

#[test]
fn newer_journal_lines_with_unknown_contract_fields_still_read() {
    use fusor_protocol::journal::JournalEntry;
    let fixture = include_str!("fixtures/journal.jsonl");
    let line = |tag: &str| -> Value {
        fixture
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v["type"] == json!(tag))
            .unwrap()
    };

    let mut claimed = line("task_claimed");
    claimed["brief"]["capabilities"]["network_hosts"] = json!(["example.com"]);
    claimed["brief"]["acceptance"][0]["cwd"] = json!("sub");
    claimed["brief"]["budget"]["tokens"] = json!(5);
    claimed["brief"]["future"] = json!(true);
    assert!(matches!(
        serde_json::from_value::<JournalEntry>(claimed).unwrap(),
        JournalEntry::TaskClaimed { .. }
    ));

    let mut result = line("task_result");
    result["result"]["report"]["future"] = json!(1);
    result["result"]["report"]["findings"][0]["column"] = json!(4);
    assert!(matches!(
        serde_json::from_value::<JournalEntry>(result).unwrap(),
        JournalEntry::TaskResult { .. }
    ));
}

#[test]
fn a_claim_without_a_role_reads_and_writes_as_before() {
    use fusor_protocol::journal::JournalEntry;
    let old = include_str!("fixtures/journal.jsonl")
        .lines()
        .find(|l| l.contains(r#""type":"task_claimed""#))
        .unwrap();
    let entry: JournalEntry = serde_json::from_str(old).unwrap();
    assert!(matches!(
        entry,
        JournalEntry::TaskClaimed { role: None, .. }
    ));
    assert_eq!(serde_json::to_string(&entry).unwrap(), old);

    let mut raw: Value = serde_json::from_str(old).unwrap();
    for role in [
        json!({"name": "docs", "source": "/w/.claude/agents/docs.md", "version": "v1"}),
        json!({"name": "docs", "source": "/w/.claude/agents/docs.md", "version": "v1",
            "model": {"provider": "anthropic", "model": "claude-test"}}),
    ] {
        raw["role"] = role;
        let entry: JournalEntry = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(entry).unwrap(), raw);
    }
}

#[test]
fn unavailable_answer_source_serializes_snake_case() {
    use fusor_protocol::journal::AnswerSource;
    let v = serde_json::to_value(AnswerSource::Unavailable).unwrap();
    assert_eq!(v, json!("unavailable"));
    let back: AnswerSource = serde_json::from_value(v).unwrap();
    assert_eq!(back, AnswerSource::Unavailable);
}

#[test]
fn undelivered_events_round_trip() {
    use fusor_protocol::UndeliveredEvent;
    let ev = LogEvent::UndeliveredEvents {
        events: vec![UndeliveredEvent {
            text: "t1 finished".into(),
            human: false,
        }],
    };
    let line = serde_json::to_string(&ev).unwrap();
    assert_eq!(
        line,
        r#"{"type":"undelivered_events","events":[{"text":"t1 finished","human":false}]}"#
    );
    assert_eq!(serde_json::from_str::<LogEvent>(&line).unwrap(), ev);
}

#[test]
fn the_folder_files_entry_round_trips() {
    use fusor_protocol::journal::JournalEntry;
    for loaded in [false, true] {
        let entry = JournalEntry::FolderFiles { loaded };
        let value = json!({"type":"folder_files", "loaded":loaded});
        assert_eq!(serde_json::to_value(&entry).unwrap(), value);
        assert_eq!(
            serde_json::from_value::<JournalEntry>(value).unwrap(),
            entry
        );
    }
}

#[test]
fn live_command_observation_round_trips_with_exit_and_cuts() {
    let written = json!({
        "type":"scout_observation",
        "observation":{
            "id":"t3a2e1","source":"tail events","time":"2026-12-19T04:00:00Z",
            "start_line":1,"end_line":6,"cut_after":[2],"omissions":["output cut"],
            "stale":false,"body":{"sha256":"a".repeat(64),"len":100},
            "command":{"directory":"/work","exit":1,"dropped_bytes":38}
        }
    });
    let read: LogEvent = serde_json::from_value(written.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), written);
}

#[test]
fn the_start_of_a_folder_session_keeps_its_identity_and_reads_legacy_entries() {
    use fusor_protocol::journal::JournalEntry;
    let old = json!({"type":"scout_init","root":"/minutes","policy_hashes":{}});
    for branch in [json!(null), json!("refs/heads/main")] {
        let mut start = old.clone();
        start["identity"] = json!("2:3");
        start["branch"] = json!({"folder":{"identity":"2:3","unborn":branch}});
        let entry: JournalEntry = serde_json::from_value(start.clone()).unwrap();
        assert_eq!(serde_json::to_value(entry).unwrap(), start);
    }
    let entry: JournalEntry = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(entry).unwrap(), old);
}

#[test]
fn a_private_draft_and_its_release_round_trip_without_changing_ordinary_turns() {
    let mut recorded = serde_json::to_value(&metered_records()[0]).unwrap();
    assert!(recorded.get("draft").is_none());
    recorded["draft"] = json!({"sha256":"ff", "len":123});
    for event in [
        recorded,
        json!({"type":"reply_released","turn":3,"text":"finished"}),
    ] {
        let parsed: LogEvent = serde_json::from_value(event.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), event);
    }
}
