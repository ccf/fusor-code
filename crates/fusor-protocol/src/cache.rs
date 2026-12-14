//! The cache lifetimes offered by providers and the intent a request expresses.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::CacheTtl;

/// A cache-write tier in a provider's usage and prices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CacheTier {
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "30m")]
    M30,
    #[serde(rename = "12h")]
    H12,
    #[serde(rename = "auto")]
    Auto,
}

impl CacheTier {
    pub const ALL: [Self; 5] = [Self::M5, Self::H1, Self::M30, Self::H12, Self::Auto];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::M5 => "5m",
            Self::H1 => "1h",
            Self::M30 => "30m",
            Self::H12 => "12h",
            Self::Auto => "auto",
        }
    }

    pub fn intent(self) -> CacheIntent {
        match self {
            Self::M5 | Self::M30 | Self::Auto => CacheIntent::Short,
            Self::H1 | Self::H12 => CacheIntent::Long,
        }
    }

    pub fn lifetime(self) -> Option<Duration> {
        let minutes = match self {
            Self::M5 => 5,
            Self::H1 => 60,
            Self::M30 => 30,
            Self::H12 => 12 * 60,
            Self::Auto => return None,
        };
        Some(Duration::from_secs(minutes * 60))
    }

    pub fn read_refreshes(self) -> bool {
        matches!(self, Self::M5 | Self::H1 | Self::M30)
    }
}

/// The requested lifetime, before the model's available tiers are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheIntent {
    Short,
    Long,
}

impl From<CacheTtl> for CacheIntent {
    fn from(ttl: CacheTtl) -> Self {
        match ttl {
            CacheTtl::FiveMinutes => Self::Short,
            CacheTtl::OneHour => Self::Long,
        }
    }
}

/// The cache-write tiers available on one model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierFamily {
    Anthropic,
    OpenAiTimed,
    ProviderDecided,
}

impl TierFamily {
    /// The short tier first, then the long tier if the model offers one.
    pub fn tiers(self) -> &'static [CacheTier] {
        match self {
            Self::Anthropic => &[CacheTier::M5, CacheTier::H1],
            Self::OpenAiTimed => &[CacheTier::M30, CacheTier::H12],
            Self::ProviderDecided => &[CacheTier::Auto],
        }
    }

    pub fn resolve(self, intent: CacheIntent) -> CacheTier {
        let tiers = self.tiers();
        tiers
            .iter()
            .copied()
            .find(|tier| tier.intent() == intent)
            .unwrap_or(tiers[0])
    }
}
