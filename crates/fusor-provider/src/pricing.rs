//! The dated price table and per-turn cost.
//!
//! Prices are USD per million tokens, held as `Decimal` and never as floats. The built-in
//! table ships in `prices.json`; a user file (`~/.fusor/prices.json`) replaces entries by
//! model id.
//!
//! Keys are `provider:model`; a bare key is an Anthropic model, so the original rows and
//! old logs price unchanged (Ruling P2). A row from another vendor names its own `source`.
//! For OpenAI rows, `cache_write_5m` and `cache_write_1h` hold the 30-minute and 12-hour
//! write rates, the short and long tiers (Ruling P4).

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use fusor_protocol::{ModelRef, ProviderId, Usage};
use rust_decimal::Decimal;
use serde::Deserialize;

/// The built-in price table.
pub const BUILTIN_PRICES: &str = include_str!("../prices.json");

/// Days after `as_of` during which the table counts as current.
const STALE_AFTER_DAYS: i64 = 60;

/// The highest rate a price file may hold, in USD per million tokens. It keeps
/// `turn_cost` infallible: `u64::MAX` tokens in every component at this rate still fits
/// in a `Decimal`, and `Usage::prompt_tokens` saturates rather than overflowing, so the
/// tier check cannot panic or wrap either.
const MAX_RATE: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);

/// Rates in USD per million tokens. Price files must write each rate as a JSON string,
/// so no rate passes through a float.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rates {
    #[serde(with = "rust_decimal::serde::str")]
    pub input: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub output: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub cache_read: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub cache_write_5m: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub cache_write_1h: Decimal,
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
    pub as_of: NaiveDate,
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
    base: Rates,
    #[serde(default)]
    long_prompt: Option<TierEntry>,
    #[serde(default)]
    context_window: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TierEntry {
    threshold: u64,
    rates: Rates,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuiltinFile {
    as_of: NaiveDate,
    source: String,
    /// Where the `context_window` values come from; for people, not read.
    #[serde(default, rename = "context_window_source")]
    _context_window_source: Option<String>,
    models: BTreeMap<String, ModelEntry>,
}

/// The override file only replaces or adds model entries; the table keeps the built-in
/// date and source.
struct OverrideFile {
    models: BTreeMap<String, ModelEntry>,
}

/// Hand-written so that any top-level key but `models` gets a message stating the rule,
/// and a repeated `models` key is an error rather than silently keeping the last copy.
/// It reads the original text in one pass, so errors keep their line and column.
impl<'de> Deserialize<'de> for OverrideFile {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OverrideFile;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with only a `models` key")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<OverrideFile, A::Error> {
                use serde::de::Error;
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

        deserializer.deserialize_map(Visitor)
    }
}

/// Loads the built-in table, then applies the override file if `override_path` names one
/// that exists. A missing override file is not an error.
pub fn load_price_table(
    builtin: &str,
    override_path: Option<&Path>,
) -> Result<PriceTable, PriceError> {
    let origin = "built-in price table";
    let file: BuiltinFile = serde_json::from_str(builtin).map_err(|error| PriceError::Parse {
        origin: origin.to_owned(),
        error,
    })?;
    let mut models = convert(file.models, origin)?;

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
            models.extend(convert(over.models, &origin)?);
        }
    }

    Ok(PriceTable {
        as_of: file.as_of,
        source: file.source,
        models,
    })
}

fn convert(
    entries: BTreeMap<String, ModelEntry>,
    origin: &str,
) -> Result<BTreeMap<String, ModelPrice>, PriceError> {
    entries
        .into_iter()
        .map(|(model, entry)| {
            check_rates(&entry.base, &model, origin)?;
            let long_prompt = match entry.long_prompt {
                Some(tier) => {
                    check_rates(&tier.rates, &model, origin)?;
                    Some((tier.threshold, tier.rates))
                }
                None => None,
            };
            let price = ModelPrice {
                base: entry.base,
                long_prompt,
                context_window: entry.context_window,
            };
            Ok((model, price))
        })
        .collect()
}

fn check_rates(rates: &Rates, model: &str, origin: &str) -> Result<(), PriceError> {
    let all = [
        rates.input,
        rates.output,
        rates.cache_read,
        rates.cache_write_5m,
        rates.cache_write_1h,
    ];
    let reason = if all.iter().any(Decimal::is_sign_negative) {
        format!("model `{model}` has a negative rate")
    } else if all.iter().any(|r| *r > MAX_RATE) {
        format!("model `{model}` has a rate above {MAX_RATE} USD per million tokens")
    } else {
        return Ok(());
    };
    Err(PriceError::Invalid {
        origin: origin.to_owned(),
        reason,
    })
}

impl PriceTable {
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

    /// The price of `model` at its provider: the `provider:model` key, else, for an
    /// Anthropic model, the bare model id (Ruling P2).
    pub fn lookup_ref(&self, model: &ModelRef) -> Option<&ModelPrice> {
        self.lookup(&model.to_string()).or_else(|| {
            (model.provider == ProviderId::Anthropic)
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
    pub fn is_stale(&self, today: NaiveDate) -> bool {
        (today - self.as_of).num_days() > STALE_AFTER_DAYS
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
    let micro = Decimal::from(usage.input) * rates.input
        + Decimal::from(usage.cache_write_5m) * rates.cache_write_5m
        + Decimal::from(usage.cache_write_1h) * rates.cache_write_1h
        + Decimal::from(usage.cache_read) * rates.cache_read
        + Decimal::from(usage.output) * rates.output;
    (micro / Decimal::from(1_000_000u32)).normalize()
}
