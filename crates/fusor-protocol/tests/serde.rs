use std::time::Duration;

use chrono::{TimeZone, Utc};
use fusor_protocol::{
    BlobRef, CacheTtl, ContentBlock, Decision, Effort, ErrorClass, LogEvent, Message, ModelRef,
    ProviderId, RequestMeta, Role, SessionMeta, SessionOutcome, StopReason, Usage,
};
use rust_decimal::Decimal;
use serde_json::json;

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
        matches!(&msg.content[0], ContentBlock::Thinking { thinking, signature }
        if thinking.is_empty() && !signature.is_empty())
    );
    assert!(matches!(&msg.content[1], ContentBlock::Text { .. }));
    assert!(matches!(&msg.content[2], ContentBlock::ToolUse { name, .. } if name == "Read"));
    assert!(matches!(msg.content.last(), Some(ContentBlock::Raw(_))));
}

#[test]
fn usage_prompt_tokens_sums_all_input_kinds() {
    let u = Usage {
        input: 10,
        cache_write_5m: 20,
        cache_write_1h: 30,
        cache_read: 40,
        output: 5,
        thinking: None,
    };
    assert_eq!(u.prompt_tokens(), 100);
}

#[test]
fn usage_add_sums_every_field() {
    let mut a = Usage {
        input: 1,
        cache_write_5m: 2,
        cache_write_1h: 3,
        cache_read: 4,
        output: 5,
        thinking: None,
    };
    let b = Usage {
        input: 10,
        cache_write_5m: 20,
        cache_write_1h: 30,
        cache_read: 40,
        output: 50,
        thinking: Some(7),
    };
    a.add(&b);
    assert_eq!(
        a,
        Usage {
            input: 11,
            cache_write_5m: 22,
            cache_write_1h: 33,
            cache_read: 44,
            output: 55,
            thinking: Some(7),
        }
    );
    a.add(&Usage::default());
    assert_eq!(a.thinking, Some(7));
}

#[test]
fn known_block_with_unexpected_field_is_kept_raw() {
    // A text block with citations must not lose them on replay.
    let raw =
        r#"{"type":"text","text":"hi","citations":[{"type":"char_location","cited_text":"x"}]}"#;
    let block: ContentBlock = serde_json::from_str(raw).unwrap();
    assert!(matches!(block, ContentBlock::Raw(_)));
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
fn log_events_round_trip() {
    let model = ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-opus-5-5".into(),
    };
    let prefix = BlobRef {
        sha256: "00ff".into(),
        len: 42,
    };
    let message = Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: "go".into() }],
    };
    let events = vec![
        LogEvent::SessionStarted {
            meta: SessionMeta {
                created_at: Utc.with_ymd_and_hms(2026, 11, 9, 12, 0, 0).unwrap(),
                cwd: "/repo".into(),
                project_root: "/repo".into(),
                model: model.clone(),
                effort: Effort::Medium,
                cache_ttl: CacheTtl::OneHour,
                unattended: true,
                fusor_version: "0.0.1".into(),
            },
        },
        LogEvent::HistoryMessage {
            message: message.clone(),
        },
        LogEvent::ModelTurn {
            model: model.model.clone(),
            request: RequestMeta {
                effort: Effort::XHigh,
                cache_ttl: CacheTtl::FiveMinutes,
                max_tokens: 64000,
                prefix: prefix.clone(),
                message_count: 1,
            },
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Raw(json!({"type":"x","b":1}))],
            },
            usage: Usage::default(),
            cost_usd: Decimal::new(1234, 4),
            stop: StopReason::EndTurn,
            duration_ms: 900,
        },
        LogEvent::ToolCall {
            id: "toolu_1".into(),
            name: "Bash".into(),
            input: json!({"command":"ls"}),
            decision: Decision::Ask {
                reason: "shell".into(),
            },
        },
        LogEvent::ToolResult {
            id: "toolu_1".into(),
            content: "a\nb".into(),
            pointer: Some(prefix),
            is_error: false,
            duration_ms: 12,
        },
        LogEvent::ProviderError {
            class: ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(30)),
            },
            attempt: 2,
        },
        LogEvent::SessionEnded {
            outcome: SessionOutcome::Paused {
                class: ErrorClass::SpendCap,
            },
        },
    ];
    for ev in events {
        let s = serde_json::to_string(&ev).unwrap();
        let back: LogEvent = serde_json::from_str(&s).unwrap();
        assert_eq!(back, ev, "{s}");
    }
}

#[test]
fn cache_ttl_serializes_as_api_values() {
    assert_eq!(
        serde_json::to_value(CacheTtl::FiveMinutes).unwrap(),
        json!("5m")
    );
    assert_eq!(
        serde_json::to_value(CacheTtl::OneHour).unwrap(),
        json!("1h")
    );
}

#[test]
fn known_block_in_other_key_order_is_kept_raw() {
    let raw = r#"{"type":"thinking","signature":"sig","thinking":"t"}"#;
    let block: ContentBlock = serde_json::from_str(raw).unwrap();
    assert!(matches!(block, ContentBlock::Raw(_)));
    assert_eq!(serde_json::to_string(&block).unwrap(), raw);
}
