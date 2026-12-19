//! Pairing profiles, in the draft format (Ruling P14): per lead and sidekick pair, what the
//! Standard and Max levels set. A profile is JSON with a closed schema, embedded in the
//! binary like `prices.json`; there are no user profile files yet.
//!
//! A level sets the lead's and the sidekick's per-request effort, a few delegation limits
//! over [`Limits`], and the routing rules the router advises from ([`crate::router`]). Standard delegates freely with
//! medium sidekick effort on the default limits; Max raises both efforts and the attempt and
//! decision limits. The efforts are the levels the profile asks for: each provider clamps
//! them to what its model accepts, as it clamps any effort.

use std::fmt;
use std::str::FromStr;
use std::sync::OnceLock;

use fusor_protocol::{Effort, ModelRef, ProviderId};
use serde::{Deserialize, Deserializer};

use crate::Limits;
pub use crate::router::RoutingRules;

/// The built-in profiles, in the order [`for_pairing`] tries them; `generic` is last.
const BUILTIN: [&str; 4] = [
    include_str!("../profiles/opus-luna.json"),
    include_str!("../profiles/opus-luna-openrouter.json"),
    include_str!("../profiles/opus-haiku.json"),
    include_str!("../profiles/generic.json"),
];

/// A pairing profile.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    /// Raised whenever a shipped value changes.
    pub version: u32,
    /// The pairing's lead, written `provider:model`; `None` in `generic`, which fits any.
    #[serde(deserialize_with = "model_ref")]
    pub lead: Option<ModelRef>,
    /// The pairing's sidekick, as `lead`.
    #[serde(deserialize_with = "model_ref")]
    pub sidekick: Option<ModelRef>,
    pub levels: Levels,
}

/// A profile's two levels.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Levels {
    pub standard: Level,
    pub max: Level,
}

/// What one level sets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Level {
    /// The lead's default effort before `--effort`, `pairEffort` or `effortLevel`.
    pub lead_effort: Effort,
    /// The sidekick's default effort before `pairEffort`.
    pub sidekick_effort: Effort,
    pub limits: LimitOverrides,
    /// Which briefs the router advises keeping on the lead.
    pub routing: RoutingRules,
}

/// The limits a level may change, each over the run's [`Limits`]; the rest stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitOverrides {
    pub max_attempts: Option<u8>,
    pub lead_decisions: Option<u8>,
    pub step_budget_max_cents: Option<u32>,
    pub step_budget_max_s: Option<u32>,
}

impl LimitOverrides {
    /// `base` with these overrides applied.
    pub fn apply(&self, base: Limits) -> Limits {
        Limits {
            max_attempts: self.max_attempts.unwrap_or(base.max_attempts),
            lead_decisions: self.lead_decisions.unwrap_or(base.lead_decisions),
            step_budget_max_cents: self
                .step_budget_max_cents
                .unwrap_or(base.step_budget_max_cents),
            step_budget_max_s: self.step_budget_max_s.unwrap_or(base.step_budget_max_s),
            ..base
        }
    }
}

/// A level's name: `--level` and the Fusor setting `profile.level` take it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LevelName {
    #[default]
    Standard,
    Max,
}

impl LevelName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Max => "max",
        }
    }
}

impl fmt::Display for LevelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A level name that is neither `standard` nor `max`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownLevel(pub String);

impl fmt::Display for UnknownLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown level {:?}: use standard or max", self.0)
    }
}

impl std::error::Error for UnknownLevel {}

impl FromStr for LevelName {
    type Err = UnknownLevel;

    fn from_str(s: &str) -> Result<Self, UnknownLevel> {
        match s {
            "standard" => Ok(Self::Standard),
            "max" => Ok(Self::Max),
            other => Err(UnknownLevel(other.to_owned())),
        }
    }
}

impl Level {
    /// `base` with this level's limit overrides and its routing rules.
    pub fn apply(&self, base: Limits) -> Limits {
        Limits {
            routing: self.routing.clone(),
            ..self.limits.apply(base)
        }
    }
}

impl Profile {
    /// Parses a profile, refusing any key the format does not have.
    pub fn parse(json: &str) -> Result<Profile, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// The level `name`.
    pub fn level(&self, name: LevelName) -> &Level {
        match name {
            LevelName::Standard => &self.levels.standard,
            LevelName::Max => &self.levels.max,
        }
    }

    /// `<name>@<version>/<level>`, as the `-p` result reports it.
    pub fn label(&self, level: LevelName) -> String {
        format!("{}@{}/{level}", self.name, self.version)
    }
}

/// The built-in profiles.
pub fn builtins() -> &'static [Profile] {
    static PROFILES: OnceLock<Vec<Profile>> = OnceLock::new();
    PROFILES.get_or_init(|| {
        BUILTIN
            .iter()
            .map(|json| Profile::parse(json).expect("a built-in profile parses"))
            .collect()
    })
}

/// The built-in profile for the pairing `lead` with `sidekick`, else `generic`.
pub fn for_pairing(lead: &ModelRef, sidekick: &ModelRef) -> &'static Profile {
    builtins()
        .iter()
        .find(|p| p.lead.as_ref() == Some(lead) && p.sidekick.as_ref() == Some(sidekick))
        .unwrap_or_else(generic)
}

/// The `generic` profile, which fits any pairing.
pub fn generic() -> &'static Profile {
    builtins()
        .iter()
        .find(|p| p.lead.is_none() && p.sidekick.is_none())
        .expect("the generic profile is built in")
}

/// A model written `provider:model`, or `null`.
fn model_ref<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ModelRef>, D::Error> {
    let Some(s) = Option::<String>::deserialize(d)? else {
        return Ok(None);
    };
    let (provider, model) = s
        .split_once(':')
        .and_then(|(p, m)| {
            let p = ProviderId::ALL.into_iter().find(|id| id.as_str() == p)?;
            (!m.is_empty()).then_some((p, m))
        })
        .ok_or_else(|| serde::de::Error::custom(format!("{s:?} is not provider:model")))?;
    Ok(Some(ModelRef {
        provider,
        model: model.to_owned(),
    }))
}
