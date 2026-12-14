//! Cache tiers per provider (plan 3, Ruling P4).
//!
//! `CacheTtl` selects short or long. Each provider has its own tiers and wire values:
//!
//! - Anthropic, direct or as an OpenRouter upstream: 5 minutes (the default, no `ttl`) and
//!   1 hour (`cache_control.ttl: "1h"`). Checked against
//!   https://platform.claude.com/docs/en/build-with-claude/prompt-caching and
//!   https://openrouter.ai/docs/features/prompt-caching on 2026-11-16.
//! - OpenAI models that take `prompt_cache_options` (GPT-5.6 and later), direct through the
//!   Responses API or through OpenRouter: 30 minutes (the default, sent as nothing) and 12
//!   hours (`prompt_cache_options.ttl: "12h"`). Both are minimums, and a read refreshes the
//!   30 minutes. Checked against
//!   https://developers.openai.com/api/docs/guides/prompt-caching on 2026-11-16.
//! - Any other model (an earlier OpenAI model, another OpenRouter upstream, a local model):
//!   Fusor sets no lifetime. Usage goes to `auto`, while `fusor stats` still assumes
//!   five minutes when classifying a miss.

use std::time::Duration;

use fusor_protocol::{
    CacheIntent, CacheTier, CacheTtl, CacheWrites, ModelRef, ProviderId, TierFamily,
};

/// The OpenRouter slug without its `~` latest-alias mark.
fn slug(model: &str) -> &str {
    model.strip_prefix('~').unwrap_or(model)
}

/// The tiers a model supports, including the upstream for an OpenRouter slug.
pub fn family(provider: ProviderId, model: &str) -> TierFamily {
    match provider {
        ProviderId::Anthropic => TierFamily::Anthropic,
        ProviderId::OpenAi if takes_cache_options(model) => TierFamily::OpenAiTimed,
        ProviderId::OpenRouter => {
            let model = slug(model);
            if model.starts_with("anthropic/") {
                TierFamily::Anthropic
            } else if model
                .strip_prefix("openai/")
                .is_some_and(takes_cache_options)
            {
                TierFamily::OpenAiTimed
            } else {
                TierFamily::ProviderDecided
            }
        }
        _ => TierFamily::ProviderDecided,
    }
}

/// Resolve once per request so the stream parser files writes against the requested
/// model, even when the response names a different model or carries no model id.
#[derive(Clone, Copy)]
pub(crate) struct RequestCache {
    family: TierFamily,
    pub tier: CacheTier,
}

impl RequestCache {
    pub fn new(provider: ProviderId, model: &str, ttl: CacheTtl) -> Self {
        let family = family(provider, model);
        Self {
            family,
            tier: family.resolve(ttl.into()),
        }
    }

    /// A split from the provider. A model with just one tier gets both counts there.
    pub fn split_writes(self, short: u64, long: u64) -> CacheWrites {
        let mut writes = CacheWrites::default();
        writes.add(self.family.resolve(CacheIntent::Short), short);
        writes.add(self.family.resolve(CacheIntent::Long), long);
        writes
    }
}

/// Whether the OpenAI `model` takes `prompt_cache_options`: GPT-5.6 and later.
fn takes_cache_options(model: &str) -> bool {
    let Some(version) = model.strip_prefix("gpt-") else {
        return false;
    };
    let digits = |s: &str| -> Option<u32> {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        s[..end].parse().ok()
    };
    let Some(major) = digits(version) else {
        return false;
    };
    let minor = version
        .split_once('.')
        .and_then(|(_, rest)| digits(rest))
        .unwrap_or(0);
    major > 5 || (major == 5 && minor >= 6)
}

/// The lifetime stats uses for this request, including its five-minute fallback.
pub fn ttl_duration(provider: ProviderId, model: &str, tier: CacheTtl) -> Duration {
    RequestCache::new(provider, model, tier)
        .tier
        .lifetime()
        .unwrap_or(Duration::from_secs(5 * 60))
}

/// The tier a model gets unless `providers.<id>.cacheTtl` pins one: the long tier for
/// Claude, whose one-hour write wins once a prefix idles past five minutes at least once an
/// hour (the spec's cache-write timing); the short tier, the provider's own default,
/// everywhere else. OpenAI's 30 minutes are refreshed by every read, and its 12-hour write
/// costs twice the 30-minute one.
pub fn default_tier(model: &ModelRef) -> CacheTtl {
    match family(model.provider, &model.model) {
        TierFamily::Anthropic => CacheTtl::OneHour,
        TierFamily::OpenAiTimed | TierFamily::ProviderDecided => CacheTtl::FiveMinutes,
    }
}

/// `prompt_cache_options` for an OpenAI `model` (its id without a vendor slug) on `tier`:
/// the long tier as `{"ttl": "12h"}`, and nothing for the short tier, which is the API's
/// default, or for a model that does not take the option.
pub(crate) fn openai_cache_options(model: &str, tier: CacheTtl) -> Option<serde_json::Value> {
    (tier == CacheTtl::OneHour && takes_cache_options(model))
        .then(|| serde_json::json!({"ttl": "12h"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_options_start_at_gpt_5_6() {
        for m in [
            "gpt-5.6",
            "gpt-5.10-mini",
            "gpt-6",
            "gpt-6-luna",
            "gpt-6.1-sol",
        ] {
            assert!(takes_cache_options(m), "{m}");
        }
        for m in [
            "gpt-5",
            "gpt-5.5",
            "gpt-5.5-pro",
            "gpt-4.1",
            "o3",
            "gpt-oss-120b",
        ] {
            assert!(!takes_cache_options(m), "{m}");
        }
    }
}
