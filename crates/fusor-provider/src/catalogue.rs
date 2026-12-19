//! Current models in display order. Tiers group the choices. Any priced model
//! with working access can take either role.

use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use fusor_protocol::{Effort, ProviderId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Lead,
    Sidekick,
}

pub struct Model {
    pub name: &'static str,
    pub description: &'static str,
    pub aliases: &'static [&'static str],
    /// The environment variable that redirects all short names for this model.
    pub override_var: Option<&'static str>,
    pub tier: Tier,
    pub highest_effort: Effort,
    pub direct: (ProviderId, &'static str),
    /// The exact OpenRouter slug, only where the route has its own checked price.
    pub openrouter: Option<&'static str>,
    /// Earlier direct IDs keep their labels for typed choices and old sessions.
    earlier: &'static [(&'static str, &'static str, &'static str)],
}

impl Model {
    /// Direct first, followed by the checked route through OpenRouter, if any.
    pub fn references(&self) -> impl Iterator<Item = (ProviderId, &'static str)> {
        std::iter::once(self.direct).chain(self.openrouter.map(|id| (OpenRouter, id)))
    }
}

pub const MODELS: &[Model] = &[
    Model {
        name: "Fable 5.2",
        description: "Most capable",
        aliases: &["fable"],
        override_var: Some("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        tier: Tier::Lead,
        highest_effort: Effort::Max,
        direct: (Anthropic, "claude-fable-5-2"),
        openrouter: None,
        earlier: &[("claude-fable-5-1", "Fable 5.1", "Earlier Fable")],
    },
    Model {
        name: "GPT-6.3 Astra",
        description: "For complex coding work",
        aliases: &["astra"],
        override_var: None,
        tier: Tier::Lead,
        highest_effort: Effort::Max,
        direct: (OpenAi, "gpt-6.3-astra"),
        openrouter: None,
        earlier: &[],
    },
    Model {
        name: "Opus 5.5",
        description: "For long coding work",
        aliases: &["opus", "best"],
        override_var: Some("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        tier: Tier::Lead,
        highest_effort: Effort::Max,
        direct: (Anthropic, "claude-opus-5-5"),
        openrouter: Some("anthropic/claude-opus-5.5"),
        earlier: &[],
    },
    Model {
        name: "GPT-6.2 Sol",
        description: "For everyday coding",
        aliases: &["sol"],
        override_var: None,
        tier: Tier::Lead,
        highest_effort: Effort::Max,
        direct: (OpenAi, "gpt-6.2-sol"),
        openrouter: None,
        earlier: &[],
    },
    Model {
        name: "Sonnet 5.5",
        description: "Routine work, lower price",
        aliases: &["sonnet"],
        override_var: Some("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        tier: Tier::Sidekick,
        highest_effort: Effort::Max,
        direct: (Anthropic, "claude-sonnet-5-5"),
        openrouter: None,
        earlier: &[],
    },
    Model {
        name: "GPT-6.1 Terra",
        description: "Lower-cost coding",
        aliases: &["terra"],
        override_var: None,
        tier: Tier::Sidekick,
        highest_effort: Effort::Max,
        direct: (OpenAi, "gpt-6.1-terra"),
        openrouter: None,
        earlier: &[],
    },
    Model {
        name: "Haiku 5.5",
        description: "Fast and cheap",
        aliases: &["haiku"],
        override_var: Some("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        tier: Tier::Sidekick,
        highest_effort: Effort::Max,
        direct: (Anthropic, "claude-haiku-5-5"),
        openrouter: Some("anthropic/claude-haiku-5.5"),
        earlier: &[],
    },
    Model {
        name: "GPT-6 Luna",
        description: "Fast and affordable",
        aliases: &["luna"],
        override_var: None,
        tier: Tier::Sidekick,
        highest_effort: Effort::Max,
        direct: (OpenAi, "gpt-6-luna"),
        openrouter: Some("openai/gpt-6-luna"),
        earlier: &[],
    },
];

/// An exact current reference, including the provider.
pub fn find(provider: ProviderId, id: &str) -> Option<&'static Model> {
    MODELS
        .iter()
        .find(|m| m.references().any(|r| r == (provider, id)))
}

pub(crate) fn by_alias(alias: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.aliases.contains(&alias))
}

/// A display label for one exact reference, including superseded versions.
pub struct Name {
    pub provider: ProviderId,
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub superseded: bool,
}

/// Earlier versions appear immediately after their replacements when in use.
pub fn names() -> impl Iterator<Item = Name> {
    MODELS.iter().flat_map(|m| {
        let current = m.references().map(|(provider, id)| Name {
            provider,
            id,
            name: m.name,
            description: m.description,
            superseded: false,
        });
        current.chain(m.earlier.iter().map(|&(id, name, description)| Name {
            provider: m.direct.0,
            id,
            name,
            description,
            superseded: true,
        }))
    })
}
