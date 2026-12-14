//! Cache tiers per provider (plan 3, Ruling P4): how long each provider keeps a prefix for
//! the short and the long tier, which tier a model gets by default, and the wire value
//! each request builder sends for it.

use std::time::Duration;

use fusor_protocol::{
    CacheIntent, ContentBlock, Effort, Message, ModelRef, ProviderId, Role, ToolSpec,
};
use fusor_provider::cache::{default_intent, ttl_duration};
use fusor_provider::{ModelRequest, SystemBlock, openai, openrouter};
use serde_json::{Map, json};

const MIN: u64 = 60;
const HOUR: u64 = 60 * MIN;

fn secs(provider: ProviderId, model: &str, intent: CacheIntent) -> u64 {
    ttl_duration(provider, model, intent).as_secs()
}

fn model(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.to_owned(),
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.to_owned(),
        description: format!("The {name} tool."),
        input_schema: json!({
            "type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]
        }),
    }
}

fn req(model: &str, intent: CacheIntent) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        system: vec![
            SystemBlock {
                text: "You are Fusor.".to_owned(),
                cache: true,
            },
            SystemBlock {
                text: "Working directory: src".to_owned(),
                cache: false,
            },
        ],
        messages: vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "Read main.rs".to_owned(),
                    extra: Map::new(),
                }],
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "call_1".to_owned(),
                    name: "read".to_owned(),
                    input: json!({"path": "main.rs"}),
                    extra: Map::new(),
                }],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".to_owned(),
                    content: "fn main() {}".to_owned(),
                    is_error: false,
                    extra: Map::new(),
                }],
            },
        ],
        tools: vec![tool("read"), tool("list")],
        max_tokens: 1000,
        effort: Effort::Medium,
        cache_intent: intent,
        session_key: Some("sess-1".to_owned()),
    }
}

#[test]
fn ttl_durations_follow_the_provider() {
    use CacheIntent::{Long, Short};
    use ProviderId::{Anthropic, Local, OpenAi, OpenRouter};
    // Anthropic, direct or as an OpenRouter upstream: 5 minutes and 1 hour.
    assert_eq!(secs(Anthropic, "claude-opus-5-5", Short), 5 * MIN);
    assert_eq!(secs(Anthropic, "claude-opus-5-5", Long), HOUR);
    assert_eq!(
        secs(OpenRouter, "anthropic/claude-opus-5.5", Short),
        5 * MIN
    );
    assert_eq!(secs(OpenRouter, "anthropic/claude-opus-5.5", Long), HOUR);
    assert_eq!(
        secs(OpenRouter, "~anthropic/claude-opus-latest", Long),
        HOUR
    );
    // OpenAI models with `prompt_cache_options` (GPT-5.6 and later): 30 minutes and 12
    // hours, direct or through OpenRouter.
    for m in ["gpt-6-luna", "gpt-6-sol", "gpt-5.6"] {
        assert_eq!(secs(OpenAi, m, Short), 30 * MIN, "{m}");
        assert_eq!(secs(OpenAi, m, Long), 12 * HOUR, "{m}");
        let routed = format!("openai/{m}");
        assert_eq!(secs(OpenRouter, &routed, Short), 30 * MIN, "{m}");
        assert_eq!(secs(OpenRouter, &routed, Long), 12 * HOUR, "{m}");
    }
    // An earlier OpenAI model, another upstream or a local model: no lifetime Fusor can
    // set, so the shortest documented one (in-memory retention, 5 to 10 minutes) for both.
    for (p, m) in [
        (OpenAi, "gpt-5.5"),
        (OpenAi, "gpt-4.1"),
        (OpenRouter, "openai/gpt-5.1"),
        (OpenRouter, "google/gemini-3-pro"),
        (Local, "llama-3"),
    ] {
        assert_eq!(secs(p, m, Short), 5 * MIN, "{p:?} {m}");
        assert_eq!(secs(p, m, Long), 5 * MIN, "{p:?} {m}");
    }
    assert_eq!(
        ttl_duration(OpenAi, "gpt-6-luna", Long),
        Duration::from_secs(12 * HOUR)
    );
}

#[test]
fn default_tiers_are_long_for_claude_and_short_otherwise() {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    assert_eq!(
        default_intent(&model(Anthropic, "claude-opus-5-5")),
        CacheIntent::Long
    );
    assert_eq!(
        default_intent(&model(OpenRouter, "anthropic/claude-opus-5.5")),
        CacheIntent::Long
    );
    // OpenAI's own default, 30 minutes, which every read refreshes.
    assert_eq!(
        default_intent(&model(OpenAi, "gpt-6-luna")),
        CacheIntent::Short
    );
    assert_eq!(
        default_intent(&model(OpenRouter, "openai/gpt-6-luna")),
        CacheIntent::Short
    );
}

#[test]
fn openai_sends_the_long_tier_and_leaves_the_short_at_the_default() {
    let long = openai::build_body(&req("gpt-6-luna", CacheIntent::Long));
    assert_eq!(
        long["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{long:#}"
    );
    let short = openai::build_body(&req("gpt-6-luna", CacheIntent::Short));
    assert!(short.get("prompt_cache_options").is_none(), "{short:#}");
    // A model without `prompt_cache_options` is never sent it.
    let old = openai::build_body(&req("gpt-5.5", CacheIntent::Long));
    assert!(old.get("prompt_cache_options").is_none(), "{old:#}");
}

#[test]
fn openrouter_sends_the_long_tier_to_an_openai_upstream() {
    let long = openrouter::build_body(&req("openai/gpt-6-luna", CacheIntent::Long), false);
    assert_eq!(
        long["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{long:#}"
    );
    assert!(long.get("cache_control").is_none(), "{long:#}");
    // The latest-alias form, `~openai/...`, is the same upstream.
    let alias = openrouter::build_body(&req("~openai/gpt-6-luna", CacheIntent::Long), false);
    assert_eq!(
        alias["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{alias:#}"
    );
    let short = openrouter::build_body(&req("openai/gpt-6-luna", CacheIntent::Short), false);
    assert!(short.get("prompt_cache_options").is_none(), "{short:#}");
    // A Claude upstream keeps `cache_control`, and never gets OpenAI's option.
    let claude =
        openrouter::build_body(&req("anthropic/claude-opus-5.5", CacheIntent::Long), false);
    assert_eq!(
        claude["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert!(claude.get("prompt_cache_options").is_none(), "{claude:#}");
}

// In fixture order, short then long for each model.
fn golden_requests() -> impl Iterator<Item = (ProviderId, ModelRequest)> {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    [
        (Anthropic, "claude-opus-5-5"),
        (OpenAi, "gpt-6-luna"),
        (OpenAi, "gpt-5.5"),
        (OpenRouter, "anthropic/claude-opus-5.5"),
        (OpenRouter, "~anthropic/claude-opus-5.5"),
        (OpenRouter, "openai/gpt-6-luna"),
        (OpenRouter, "~openai/gpt-6-luna"),
        (OpenRouter, "openai/gpt-5.5"),
        (OpenRouter, "google/gemini-3-pro"),
    ]
    .into_iter()
    .flat_map(|(provider, model)| {
        [CacheIntent::Short, CacheIntent::Long].map(|intent| (provider, req(model, intent)))
    })
}

fn request_bytes(provider: ProviderId, request: &ModelRequest) -> Vec<u8> {
    let body = match provider {
        ProviderId::Anthropic => fusor_provider::anthropic::build_body(request),
        ProviderId::OpenAi => openai::build_body(request),
        ProviderId::OpenRouter => openrouter::build_body(request, false),
        ProviderId::Local => unreachable!(),
    };
    serde_json::to_vec(&body).unwrap()
}

// Captured from the builders and prefix_bytes at 3881d0ff. Compare the serialized
// bytes directly, including key order and the distinction between absent and null.
#[test]
fn request_bytes_are_unchanged_for_each_provider() {
    let mut expected = include_str!("fixtures/cache_requests.jsonl").lines();
    for (provider, request) in golden_requests() {
        assert_eq!(
            request_bytes(provider, &request),
            expected.next().unwrap().as_bytes(),
            "{provider:?} {} {:?}",
            request.model,
            request.cache_intent
        );
    }
    assert!(expected.next().is_none());
}

#[test]
fn prefix_bytes_are_unchanged_for_each_provider() {
    let mut expected = include_str!("fixtures/cache_prefixes.jsonl").lines();
    for (provider, request) in golden_requests() {
        assert_eq!(
            fusor_provider::prefix::prefix_bytes(&request),
            expected.next().unwrap().as_bytes(),
            "{provider:?} {} {:?}",
            request.model,
            request.cache_intent
        );
    }
    assert!(expected.next().is_none());
}
