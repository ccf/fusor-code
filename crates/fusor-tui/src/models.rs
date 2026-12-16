//! Friendly model names, keyed by provider and model id.

use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use fusor_protocol::{ModelRef, ProviderId};

const NAMES: &[(ProviderId, &str, &str)] = &[
    (Anthropic, "claude-fable-5-2", "Fable 5.2"),
    (Anthropic, "claude-fable-5-1", "Fable 5.1"),
    (Anthropic, "claude-opus-5-5", "Opus 5.5"),
    (Anthropic, "claude-sonnet-5-5", "Sonnet 5.5"),
    (Anthropic, "claude-haiku-5-5", "Haiku 5.5"),
    (OpenAi, "gpt-6-luna", "GPT-6 Luna"),
    (OpenRouter, "anthropic/claude-opus-5.5", "Opus 5.5"),
    (OpenRouter, "openai/gpt-6-luna", "GPT-6 Luna"),
    (OpenRouter, "anthropic/claude-haiku-5.5", "Haiku 5.5"),
];

pub(crate) fn name(model: &ModelRef) -> String {
    for &(provider, id, name) in NAMES {
        if provider == model.provider && id == model.model {
            return name.to_owned();
        }
    }
    model.model.clone()
}

#[cfg(test)]
mod tests;
