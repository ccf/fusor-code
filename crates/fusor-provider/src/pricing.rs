//! The dated price table and per-turn cost.
//!
//! Prices are USD per million tokens, held as `Decimal` and never as floats. The built-in
//! table ships in `prices.json`; a user file (`~/.fusor/prices.json`) replaces entries by
//! model id.
//!
//! Keys are `provider:model`; a bare key is an Anthropic model, so the original rows and
//! old logs price unchanged (Ruling P2). A row from another vendor names its own `source`.
//! Write rates use each model's cache tiers. Old files and logs use `5m` and `1h` for
//! every provider's short and long tiers.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use fusor_protocol::{CacheIntent, CacheTier, ModelRef, ProviderId, TierFamily, Usage};
use rust_decimal::Decimal;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use time::Date;

use crate::{cache, catalogue};

/// The built-in price table.
pub const BUILTIN_PRICES: &str = include_str!("../prices.json");

/// Days after `as_of` during which the table counts as current.
const STALE_AFTER_DAYS: i64 = 60;

/// The highest rate a price file may hold, in USD per million tokens. It keeps
/// `turn_cost` infallible: `u64::MAX` tokens in every component at this rate still fits
/// in a `Decimal`, and `Usage::prompt_tokens` saturates rather than overflowing, so the
/// tier check cannot panic or wrap either.
const MAX_RATE: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);

/// Rates in USD per million tokens, with exactly the model's cache tiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rates {
    pub input: Decimal,
    pub output: Decimal,
    pub cache_read: Decimal,
    pub cache_write: BTreeMap<CacheTier, Decimal>,
}

impl Rates {
    fn write_rate(&self, tier: CacheTier) -> Decimal {
        if let Some(rate) = self.cache_write.get(&tier) {
            return *rate;
        }
        // Older logs named every provider's tiers after Anthropic's. On replay,
        // both old names map to the only rate of a single-tier model.
        if matches!(tier, CacheTier::M5 | CacheTier::H1) {
            for (&own, &rate) in &self.cache_write {
                if own.intent() == tier.intent() || own == CacheTier::Auto {
                    return rate;
                }
            }
        }
        // An unexpected tier on replay must not understate restored spend.
        self.cache_write
            .values()
            .copied()
            .max()
            .unwrap_or(self.input)
    }
}

/// One model's price. When a turn's `prompt_tokens` is strictly greater than the
/// `long_prompt` threshold, the tier's rates price every component of that turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPrice {
    pub base: Rates,
    pub long_prompt: Option<(u64, Rates)>,
    /// The model's context window in tokens, from the vendor's model page; `None` when
    /// unknown, which turns compaction off.
    pub context_window: Option<u64>,
}

/// A dated price table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceTable {
    pub as_of: Date,
    pub source: String,
    pub models: BTreeMap<String, ModelPrice>,
}

#[derive(Debug)]
pub enum PriceError {
    /// The model has no price. Unattended runs refuse to start.
    Missing { model: String },
    /// A price file could not be read.
    Io { path: PathBuf, error: io::Error },
    /// A price file is not valid JSON of the expected shape.
    Parse {
        origin: String,
        error: serde_json::Error,
    },
    /// A price file parsed but holds an unusable value.
    Invalid { origin: String, reason: String },
}

impl fmt::Display for PriceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { model } => write!(
                f,
                "no price for model `{model}`: add it to ~/.fusor/prices.json"
            ),
            Self::Io { path, error } => write!(f, "reading {}: {error}", path.display()),
            Self::Parse { origin, error } => write!(f, "parsing {origin}: {error}"),
            Self::Invalid { origin, reason } => write!(f, "{origin}: {reason}"),
        }
    }
}

impl std::error::Error for PriceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { error, .. } => Some(error),
            Self::Parse { error, .. } => Some(error),
            Self::Missing { .. } | Self::Invalid { .. } => None,
        }
    }
}

/// The on-disk shape of one model entry.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelEntry {
    /// Where a row's prices were copied from, when it differs from the table's source.
    /// Documentation only: it is not kept in the loaded table.
    #[serde(default, rename = "source")]
    _source: Option<String>,
    base: RateEntry,
    #[serde(default)]
    long_prompt: Option<TierEntry>,
    #[serde(default)]
    context_window: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TierEntry {
    threshold: u64,
    rates: RateEntry,
}

/// Even inside the write map each rate must be a JSON string, never a float.
#[derive(Clone, Copy, Deserialize)]
struct Rate(#[serde(with = "rust_decimal::serde::str")] Decimal);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RateEntry {
    input: Rate,
    output: Rate,
    cache_read: Rate,
    // Keep names until validation so an unknown tier's error can name the model.
    #[serde(default, deserialize_with = "write_rates")]
    cache_write: Option<BTreeMap<String, Rate>>,
    #[serde(default, deserialize_with = "present")]
    cache_write_5m: Option<Rate>,
    #[serde(default, deserialize_with = "present")]
    cache_write_1h: Option<Rate>,
}

fn write_rates<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<BTreeMap<String, Rate>>, D::Error> {
    struct WriteRates;

    impl<'de> Visitor<'de> for WriteRates {
        type Value = BTreeMap<String, Rate>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object of write rates keyed by cache tier")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rates = BTreeMap::new();
            while let Some(tier) = map.next_key::<String>()? {
                if rates.contains_key(&tier) {
                    return Err(A::Error::custom(format!(
                        "duplicate cache_write tier `{tier}`"
                    )));
                }
                rates.insert(tier, map.next_value()?);
            }
            Ok(rates)
        }
    }

    d.deserialize_map(WriteRates).map(Some)
}

/// A write field may be absent, but an explicit null is invalid in either format.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Keep the row name on parse errors inside a model, including duplicate write tiers.
struct ModelEntries(BTreeMap<String, ModelEntry>);

impl<'de> Deserialize<'de> for ModelEntries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Models;

        impl<'de> Visitor<'de> for Models {
            type Value = ModelEntries;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of prices keyed by model")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut models = BTreeMap::new();
                while let Some(model) = map.next_key::<String>()? {
                    let entry = map
                        .next_value()
                        .map_err(|err| A::Error::custom(format!("model `{model}`: {err}")))?;
                    models.insert(model, entry);
                }
                Ok(ModelEntries(models))
            }
        }

        d.deserialize_map(Models)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltinFile {
    #[serde(deserialize_with = "fusor_protocol::timestamp::deserialize_date")]
    as_of: Date,
    source: String,
    /// Where the `context_window` values come from; for people, not read.
    #[serde(default, rename = "context_window_source")]
    _context_window_source: Option<String>,
    models: ModelEntries,
}

/// The override file only replaces or adds model entries; the table keeps the built-in
/// date and source.
struct OverrideFile {
    models: ModelEntries,
}

/// Hand-written so that any top-level key but `models` gets a message stating the rule,
/// and a repeated `models` key is an error rather than silently keeping the last copy.
/// It reads the original text in one pass, so errors keep their line and column.
impl<'de> Deserialize<'de> for OverrideFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Overrides;

        impl<'de> Visitor<'de> for Overrides {
            type Value = OverrideFile;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with only a `models` key")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut models = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key != "models" {
                        return Err(A::Error::custom(format!(
                            "an override file may contain only `models`; found `{key}`"
                        )));
                    }
                    if models.is_some() {
                        return Err(A::Error::duplicate_field("models"));
                    }
                    models = Some(map.next_value()?);
                }
                let models = models.ok_or_else(|| A::Error::missing_field("models"))?;
                Ok(OverrideFile { models })
            }
        }

        deserializer.deserialize_map(Overrides)
    }
}

/// Loads the built-in table, then applies the override file if `override_path` names one
/// that exists. A missing override file is not an error. For catalogue models an
/// override without a context window keeps the bundled window for that reference.
pub fn load_price_table(
    builtin: &str,
    override_path: Option<&Path>,
) -> Result<PriceTable, PriceError> {
    let origin = "built-in price table";
    let file: BuiltinFile = serde_json::from_str(builtin).map_err(|error| PriceError::Parse {
        origin: origin.to_owned(),
        error,
    })?;
    let mut table = PriceTable {
        as_of: file.as_of,
        source: file.source,
        models: convert(file.models, origin)?,
    };

    if let Some(path) = override_path {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(PriceError::Io {
                    path: path.to_owned(),
                    error,
                });
            }
        };
        if let Some(text) = text {
            let origin = path.display().to_string();
            let over: OverrideFile =
                serde_json::from_str(&text).map_err(|error| PriceError::Parse {
                    origin: origin.clone(),
                    error,
                })?;
            let mut overrides = convert(over.models, &origin)?;
            // Look up windows before merging so a bare Claude override cannot
            // supply the window for a qualified override in the same file.
            for (key, price) in &mut overrides {
                price.context_window = price.context_window.or_else(|| table.listed_window(key));
            }
            table.models.extend(overrides);
        }
    }

    Ok(table)
}

fn convert(
    ModelEntries(entries): ModelEntries,
    origin: &str,
) -> Result<BTreeMap<String, ModelPrice>, PriceError> {
    entries
        .into_iter()
        .map(|(model, entry)| {
            let family = row_family(&model);
            let rates = |block: RateEntry| {
                block.resolve(family).map_err(|reason| PriceError::Invalid {
                    origin: origin.to_owned(),
                    reason: format!("model `{model}` {reason}"),
                })
            };
            let base = rates(entry.base)?;
            let long_prompt = match entry.long_prompt {
                Some(tier) => Some((tier.threshold, rates(tier.rates)?)),
                None => None,
            };
            let price = ModelPrice {
                base,
                long_prompt,
                context_window: entry.context_window,
            };
            Ok((model, price))
        })
        .collect()
}

/// Price rows name exact ids, with Anthropic implied for bare keys.
fn row_model(key: &str) -> Option<(ProviderId, &str)> {
    let Some((provider, model)) = key.split_once(':') else {
        return Some((ProviderId::Anthropic, key));
    };
    ProviderId::ALL
        .into_iter()
        .find(|id| id.as_str() == provider)
        .map(|id| (id, model))
}

/// The cache family of a `provider:model` row in prices or stats. Bare price keys are
/// Anthropic models.
pub fn row_family(key: &str) -> TierFamily {
    row_model(key).map_or(TierFamily::ProviderDecided, |(provider, model)| {
        cache::family(provider, model)
    })
}

impl RateEntry {
    fn resolve(self, family: TierFamily) -> Result<Rates, String> {
        if self.cache_write.is_some()
            && (self.cache_write_5m.is_some() || self.cache_write_1h.is_some())
        {
            return Err("mixes cache_write with legacy write rates".into());
        }
        let mut named = self.cache_write.unwrap_or_default();
        // Validate every supplied rate before a single-tier family drops the legacy 1h rate.
        for Rate(rate) in [self.input, self.output, self.cache_read]
            .into_iter()
            .chain(self.cache_write_5m)
            .chain(self.cache_write_1h)
            .chain(named.values().copied())
        {
            if rate.is_sign_negative() {
                return Err("has a negative rate".into());
            }
            if rate > MAX_RATE {
                return Err(format!(
                    "has a rate above {MAX_RATE} USD per million tokens"
                ));
            }
        }

        let mut cache_write = BTreeMap::new();
        for &tier in family.tiers() {
            let legacy = match tier.intent() {
                CacheIntent::Short => self.cache_write_5m,
                CacheIntent::Long => self.cache_write_1h,
            };
            let rate = named
                .remove(tier.as_str())
                .or(legacy)
                .or((tier == CacheTier::Auto).then_some(self.input))
                .ok_or_else(|| format!("is missing a cache_write rate for `{}`", tier.as_str()))?;
            cache_write.insert(tier, rate.0);
        }
        if let Some(name) = named.keys().next() {
            return Err(format!(
                "has a cache_write rate for unsupported tier `{name}`"
            ));
        }
        Ok(Rates {
            input: self.input.0,
            output: self.output.0,
            cache_read: self.cache_read.0,
            cache_write,
        })
    }
}

impl PriceTable {
    fn listed_window(&self, key: &str) -> Option<u64> {
        let (provider, id) = row_model(key)?;
        catalogue::find(provider, id)?;
        let model = ModelRef {
            provider,
            model: id.to_owned(),
        };
        self.lookup_ref(&model)?.context_window
    }

    pub fn lookup(&self, model: &str) -> Option<&ModelPrice> {
        self.models.get(model)
    }

    /// Like `lookup`, but a missing price is an error. Unattended runs call this before
    /// their first request.
    pub fn require(&self, model: &str) -> Result<&ModelPrice, PriceError> {
        self.lookup(model).ok_or_else(|| PriceError::Missing {
            model: model.to_owned(),
        })
    }

    /// Try `provider:model` first, then a bare Anthropic id (Ruling P2).
    /// A bare id that starts with a provider name, such as `openai:gpt-x`, would
    /// match another provider's qualified row, so it needs its exact qualified price.
    /// Other colons, such as a window suffix in `claude-x:1m`, keep the bare lookup.
    pub fn lookup_ref(&self, model: &ModelRef) -> Option<&ModelPrice> {
        let names_a_provider = model
            .model
            .split_once(':')
            .is_some_and(|(head, _)| ProviderId::ALL.iter().any(|p| p.as_str() == head));
        self.lookup(&model.to_string()).or_else(|| {
            (model.provider == ProviderId::Anthropic && !names_a_provider)
                .then(|| self.lookup(&model.model))
                .flatten()
        })
    }

    /// Like `lookup_ref`, but a missing price is an error naming `provider:model`.
    pub fn require_ref(&self, model: &ModelRef) -> Result<&ModelPrice, PriceError> {
        self.lookup_ref(model).ok_or_else(|| PriceError::Missing {
            model: model.to_string(),
        })
    }

    /// True once `today` is more than 60 days after `as_of`: costs are then labelled
    /// "estimate may be stale".
    pub fn is_stale(&self, today: Date) -> bool {
        (today - self.as_of).whole_days() > STALE_AFTER_DAYS
    }
}

/// The USD cost of one turn.
///
/// Call once per request; never on an aggregated Usage (the tier would be chosen on the
/// summed prompt). Sum the returned costs instead.
///
/// `usage.thinking` is not priced: `output` must count every billed output token.
/// Anthropic reports thinking inside `output` and leaves `thinking` as `None`.
pub fn turn_cost(price: &ModelPrice, usage: &Usage) -> Decimal {
    let rates = match &price.long_prompt {
        Some((threshold, tier)) if usage.prompt_tokens() > *threshold => tier,
        _ => &price.base,
    };
    let writes: Decimal = usage
        .cache_writes
        .iter()
        .map(|(tier, count)| Decimal::from(count) * rates.write_rate(tier))
        .sum();
    let micro = Decimal::from(usage.input) * rates.input
        + writes
        + Decimal::from(usage.cache_read) * rates.cache_read
        + Decimal::from(usage.output) * rates.output;
    (micro / Decimal::from(1_000_000u32)).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_tier_names_on_an_openai_row_price_as_30m_and_12h() {
        let table = load_price_table(BUILTIN_PRICES, None).unwrap();
        let price = table.require("openai:gpt-6-luna").unwrap();
        let threshold = price.long_prompt.as_ref().unwrap().0;
        for n in [threshold, threshold + 1] {
            let cost = |tier| turn_cost(price, &Usage::with_write(tier, n));
            assert_eq!(cost(CacheTier::M5), cost(CacheTier::M30), "{n} writes");
            assert_eq!(cost(CacheTier::H1), cost(CacheTier::H12), "{n} writes");
        }
    }
}
