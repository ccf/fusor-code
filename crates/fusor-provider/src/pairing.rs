//! The default pairing: the lead and the sidekick a run uses when no model is named, from
//! the provider keys present (Ruling P10).

use std::collections::BTreeSet;
use std::fmt;

use fusor_protocol::{ModelRef, ProviderId};

/// The pairing's lead, Opus 5.5.
pub const LEAD: &str = "claude-opus-5-5";
/// The pairing's sidekick, GPT-6 Luna.
pub const SIDEKICK: &str = "gpt-6-luna";
/// The sidekick when only an Anthropic key is present.
pub const FALLBACK_SIDEKICK: &str = "claude-haiku-5-5";
/// The lead through OpenRouter, in OpenRouter's slug.
pub const OPENROUTER_LEAD: &str = "anthropic/claude-opus-5.5";
/// The sidekick through OpenRouter, in OpenRouter's slug.
pub const OPENROUTER_SIDEKICK: &str = "openai/gpt-6-luna";
/// The label of the Anthropic-only pairing.
pub const FALLBACK_LABEL: &str = "same-vendor fallback";

/// A lead and a sidekick, and what to call the pair when it is not the spec's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    pub lead: ModelRef,
    pub sidekick: ModelRef,
    pub label: Option<&'static str>,
}

/// No pairing runs with the keys present: none, or an OpenAI key alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoPairing {
    pub available: BTreeSet<ProviderId>,
}

impl fmt::Display for NoPairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.available.contains(&ProviderId::OpenAi) {
            f.write_str(
                "an OpenAI key alone cannot run the lead: set ANTHROPIC_API_KEY too (Opus 5.5 \
                 leads, GPT-6 Luna is the sidekick), or OPENROUTER_API_KEY for both, or run \
                 `fusor setup`",
            )
        } else {
            f.write_str(
                "no provider key found: set ANTHROPIC_API_KEY and OPENAI_API_KEY, or \
                 OPENROUTER_API_KEY alone, or ANTHROPIC_API_KEY alone (Opus with Haiku), or \
                 run `fusor setup`",
            )
        }
    }
}

impl std::error::Error for NoPairing {}

fn at(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.to_owned(),
    }
}

/// The pairing the keys in `available` give: direct Anthropic and OpenAI keys give Opus 5.5
/// with Luna; otherwise an OpenRouter key gives the same pair through OpenRouter; otherwise
/// an Anthropic key gives Opus 5.5 with Haiku 5.5, labelled [`FALLBACK_LABEL`].
pub fn default_pairing(available: &BTreeSet<ProviderId>) -> Result<Pairing, NoPairing> {
    pairings(available)
        .into_iter()
        .next()
        .ok_or_else(|| NoPairing {
            available: available.clone(),
        })
}

/// All the pairs these keys can run, in the order Fusor recommends them.
pub fn pairings(available: &BTreeSet<ProviderId>) -> Vec<Pairing> {
    let has = |p| available.contains(&p);
    let mut pairs = Vec::new();
    if has(ProviderId::Anthropic) && has(ProviderId::OpenAi) {
        pairs.push(Pairing {
            lead: at(ProviderId::Anthropic, LEAD),
            sidekick: at(ProviderId::OpenAi, SIDEKICK),
            label: None,
        });
    }
    if has(ProviderId::OpenRouter) {
        pairs.push(Pairing {
            lead: at(ProviderId::OpenRouter, OPENROUTER_LEAD),
            sidekick: at(ProviderId::OpenRouter, OPENROUTER_SIDEKICK),
            label: None,
        });
    }
    if has(ProviderId::Anthropic) {
        pairs.push(Pairing {
            lead: at(ProviderId::Anthropic, LEAD),
            sidekick: at(ProviderId::Anthropic, FALLBACK_SIDEKICK),
            label: Some(FALLBACK_LABEL),
        });
    }
    pairs
}
