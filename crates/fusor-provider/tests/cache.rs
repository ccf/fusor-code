//! Cache tiers per provider (plan 3, Ruling P4): how long each provider keeps a prefix for
//! the short and the long tier, which tier a model gets by default, and the wire value
//! each request builder sends for it.

use std::time::Duration;

use fusor_protocol::{CacheTtl, ContentBlock, Effort, Message, ModelRef, ProviderId, Role};
use fusor_provider::cache::{default_tier, ttl_duration};
use fusor_provider::{ModelRequest, SystemBlock, openai, openrouter};
use serde_json::{Map, json};

const MIN: u64 = 60;
const HOUR: u64 = 60 * MIN;

fn secs(provider: ProviderId, model: &str, tier: CacheTtl) -> u64 {
    ttl_duration(provider, model, tier).as_secs()
}

fn model(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.to_owned(),
    }
}

fn req(model: &str, ttl: CacheTtl) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        system: vec![SystemBlock {
            text: "You are Fusor.".to_owned(),
            cache: true,
        }],
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "hi".to_owned(),
                extra: Map::new(),
            }],
        }],
        tools: vec![],
        max_tokens: 1000,
        effort: Effort::Medium,
        cache_ttl: ttl,
        session_key: None,
    }
}

#[test]
fn ttl_durations_follow_the_provider() {
    use CacheTtl::{FiveMinutes as Short, OneHour as Long};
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
        default_tier(&model(Anthropic, "claude-opus-5-5")),
        CacheTtl::OneHour
    );
    assert_eq!(
        default_tier(&model(OpenRouter, "anthropic/claude-opus-5.5")),
        CacheTtl::OneHour
    );
    // OpenAI's own default, 30 minutes, which every read refreshes.
    assert_eq!(
        default_tier(&model(OpenAi, "gpt-6-luna")),
        CacheTtl::FiveMinutes
    );
    assert_eq!(
        default_tier(&model(OpenRouter, "openai/gpt-6-luna")),
        CacheTtl::FiveMinutes
    );
}

#[test]
fn openai_sends_the_long_tier_and_leaves_the_short_at_the_default() {
    let long = openai::build_body(&req("gpt-6-luna", CacheTtl::OneHour));
    assert_eq!(
        long["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{long:#}"
    );
    let short = openai::build_body(&req("gpt-6-luna", CacheTtl::FiveMinutes));
    assert!(short.get("prompt_cache_options").is_none(), "{short:#}");
    // A model without `prompt_cache_options` is never sent it.
    let old = openai::build_body(&req("gpt-5.5", CacheTtl::OneHour));
    assert!(old.get("prompt_cache_options").is_none(), "{old:#}");
}

#[test]
fn openrouter_sends_the_long_tier_to_an_openai_upstream() {
    let long = openrouter::build_body(&req("openai/gpt-6-luna", CacheTtl::OneHour), false);
    assert_eq!(
        long["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{long:#}"
    );
    assert!(long.get("cache_control").is_none(), "{long:#}");
    // The latest-alias form, `~openai/...`, is the same upstream.
    let alias = openrouter::build_body(&req("~openai/gpt-6-luna", CacheTtl::OneHour), false);
    assert_eq!(
        alias["prompt_cache_options"],
        json!({"ttl": "12h"}),
        "{alias:#}"
    );
    let short = openrouter::build_body(&req("openai/gpt-6-luna", CacheTtl::FiveMinutes), false);
    assert!(short.get("prompt_cache_options").is_none(), "{short:#}");
    // A Claude upstream keeps `cache_control`, and never gets OpenAI's option.
    let claude =
        openrouter::build_body(&req("anthropic/claude-opus-5.5", CacheTtl::OneHour), false);
    assert_eq!(
        claude["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert!(claude.get("prompt_cache_options").is_none(), "{claude:#}");
}
