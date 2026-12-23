//! Token usage, model identity and per-request settings.

use std::fmt;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{CacheIntent, CacheTier, present};

/// Write counts indexed by tier. A running total can include every provider at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheWrites([u64; CacheTier::ALL.len()]);

impl CacheWrites {
    pub fn get(&self, tier: CacheTier) -> u64 {
        self.0[tier as usize]
    }

    pub fn add(&mut self, tier: CacheTier, n: u64) {
        let count = &mut self.0[tier as usize];
        *count = count.saturating_add(n);
    }

    /// Non-zero counts, in tier order.
    pub fn iter(&self) -> impl Iterator<Item = (CacheTier, u64)> + '_ {
        CacheTier::ALL
            .into_iter()
            .map(|t| (t, self.get(t)))
            .filter(|&(_, n)| n != 0)
    }

    pub fn total(&self) -> u64 {
        self.0.into_iter().fold(0, u64::saturating_add)
    }

    fn sum_for(&self, intent: CacheIntent) -> u64 {
        self.iter()
            .filter(|(tier, _)| tier.intent() == intent)
            .map(|(_, n)| n)
            .fold(0, u64::saturating_add)
    }

    pub fn short(&self) -> u64 {
        self.sum_for(CacheIntent::Short)
    }

    pub fn long(&self) -> u64 {
        self.sum_for(CacheIntent::Long)
    }
}

impl Serialize for CacheWrites {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for CacheWrites {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Writes;

        impl<'de> Visitor<'de> for Writes {
            type Value = CacheWrites;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of token counts keyed by cache tier")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<CacheWrites, A::Error> {
                let mut writes = CacheWrites::default();
                let mut seen = [false; CacheTier::ALL.len()];
                while let Some((tier, count)) = map.next_entry::<CacheTier, u64>()? {
                    if seen[tier as usize] {
                        return Err(A::Error::duplicate_field(tier.as_str()));
                    }
                    seen[tier as usize] = true;
                    writes.add(tier, count);
                }
                Ok(writes)
            }
        }

        deserializer.deserialize_map(Writes)
    }
}

/// Token counts for one request, or a running total.
///
/// Anthropic reports thinking inside `output`, so `thinking` stays `None` there.
///
/// `Usage` is written into session logs: a new field needs `#[serde(default)]` so old
/// logs still parse.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub cache_writes: CacheWrites,
    pub cache_read: u64,
    pub output: u64,
    pub thinking: Option<u64>,
}

impl<'de> Deserialize<'de> for Usage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct LoggedUsage {
            input: u64,
            #[serde(default, deserialize_with = "present")]
            cache_writes: Option<CacheWrites>,
            #[serde(default, deserialize_with = "present")]
            cache_write_5m: Option<u64>,
            #[serde(default, deserialize_with = "present")]
            cache_write_1h: Option<u64>,
            cache_read: u64,
            output: u64,
            thinking: Option<u64>,
        }

        let u = LoggedUsage::deserialize(deserializer)?;
        let cache_writes = match (u.cache_writes, u.cache_write_5m, u.cache_write_1h) {
            (Some(writes), None, None) => writes,
            (None, Some(five), Some(hour)) => {
                let mut writes = CacheWrites::default();
                writes.add(CacheTier::M5, five);
                writes.add(CacheTier::H1, hour);
                writes
            }
            _ => {
                return Err(D::Error::custom(
                    "expected either cache_writes or both cache_write_5m and cache_write_1h",
                ));
            }
        };
        Ok(Self {
            input: u.input,
            cache_writes,
            cache_read: u.cache_read,
            output: u.output,
            thinking: u.thinking,
        })
    }
}

impl Usage {
    /// A single cache write with all other counts zero.
    pub fn with_write(tier: CacheTier, n: u64) -> Self {
        let mut usage = Self::default();
        usage.cache_writes.add(tier, n);
        usage
    }

    /// All prompt-side tokens: uncached input, cache writes and cache reads.
    /// Saturates at `u64::MAX`, so a huge prompt never wraps below a pricing threshold.
    pub fn prompt_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cache_writes.total())
            .saturating_add(self.cache_read)
    }

    /// Adds `other` into `self`, saturating each field at `u64::MAX`. `thinking` stays
    /// `None` only if both sides are `None`.
    pub fn add(&mut self, other: &Usage) {
        self.input = self.input.saturating_add(other.input);
        for (tier, n) in other.cache_writes.iter() {
            self.cache_writes.add(tier, n);
        }
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.output = self.output.saturating_add(other.output);
        self.thinking = match (self.thinking, other.thinking) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
        };
    }
}

/// A model provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Anthropic,
    OpenAi,
    OpenRouter,
    Local,
}

impl ProviderId {
    /// Every provider, in the order messages list them.
    pub const ALL: [ProviderId; 4] = [Self::Anthropic, Self::OpenAi, Self::OpenRouter, Self::Local];

    /// The provider's name, as `provider:model` and the session log write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::Local => "local",
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A model at a provider.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: ProviderId,
    pub model: String,
}

/// `provider:model`, such as `openai:gpt-6-luna` (Ruling P1).
impl fmt::Display for ModelRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.provider, self.model)
    }
}

/// Why the model stopped. Unrecognised API values are kept in `Other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    PauseTurn,
    Other(String),
}

impl StopReason {
    /// The API's string for this stop reason.
    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::ToolUse => "tool_use",
            Self::MaxTokens => "max_tokens",
            Self::Refusal => "refusal",
            Self::PauseTurn => "pause_turn",
            Self::Other(s) => s,
        }
    }
}

impl From<&str> for StopReason {
    fn from(s: &str) -> Self {
        match s {
            "end_turn" => Self::EndTurn,
            "tool_use" => Self::ToolUse,
            "max_tokens" => Self::MaxTokens,
            "refusal" => Self::Refusal,
            "pause_turn" => Self::PauseTurn,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl Serialize for StopReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StopReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from(String::deserialize(deserializer)?.as_str()))
    }
}

/// Reasoning effort, sent as `output_config.effort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}
