use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use chrono::NaiveDate;
use fusor_protocol::Usage;
use fusor_provider::pricing::{
    BUILTIN_PRICES, ModelPrice, PriceError, PriceTable, load_price_table, turn_cost,
};
use rust_decimal::Decimal;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn builtin() -> PriceTable {
    load_price_table(BUILTIN_PRICES, None).unwrap()
}

fn date(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// A scratch directory for one test, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fusor-pricing-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn builtin_table_has_the_dated_source_and_exact_rates() {
    let t = builtin();
    assert_eq!(t.as_of, date(2026, 11, 7));
    assert_eq!(
        t.source,
        "https://platform.claude.com/docs/en/about-claude/pricing"
    );
    assert_eq!(t.models.len(), 2);

    let opus = t.lookup("claude-opus-5-5").unwrap();
    assert_eq!(opus.base.input, d("4.00"));
    assert_eq!(opus.base.output, d("20.00"));
    assert_eq!(opus.base.cache_read, d("0.20"));
    assert_eq!(opus.base.cache_write_5m, d("5.00"));
    assert_eq!(opus.base.cache_write_1h, d("8.00"));
    assert!(opus.long_prompt.is_none());

    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    assert_eq!(haiku.base.input, d("0.10"));
    assert_eq!(haiku.base.output, d("0.50"));
    assert_eq!(haiku.base.cache_read, d("0.01"));
    assert_eq!(haiku.base.cache_write_5m, d("0.125"));
    assert_eq!(haiku.base.cache_write_1h, d("0.20"));
    let (threshold, tier) = haiku.long_prompt.as_ref().unwrap();
    assert_eq!(*threshold, 100_000);
    assert_eq!(tier.input, d("0.50"));
    assert_eq!(tier.output, d("2.50"));
    assert_eq!(tier.cache_read, d("0.05"));
    assert_eq!(tier.cache_write_5m, d("0.625"));
    assert_eq!(tier.cache_write_1h, d("1.00"));
}

#[test]
fn opus_turn_cost_matches_hand_computed() {
    let t = builtin();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let u = Usage {
        input: 2_000,
        cache_write_1h: 10_000,
        cache_read: 80_000,
        output: 3_000,
        ..Usage::default()
    };
    // = 2000*4 + 10000*8 + 80000*0.20 + 3000*20 = 164_000 µ$ → $0.164
    assert_eq!(turn_cost(opus, &u), d("0.164"));
}

#[test]
fn opus_cache_write_5m_is_priced() {
    let t = builtin();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let u = Usage {
        cache_write_5m: 1_000_000,
        ..Usage::default()
    };
    assert_eq!(turn_cost(opus, &u), d("5.00"));
}

#[test]
fn haiku_long_prompt_uses_upper_tier() {
    let t = builtin();
    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    let u = Usage {
        input: 120_000,
        output: 1_000,
        ..Usage::default()
    };
    // 120000*0.50 + 1000*2.50 = $0.0625
    assert_eq!(turn_cost(haiku, &u), d("0.0625"));
}

#[test]
fn haiku_tier_prices_every_component_and_counts_cached_prompt_tokens() {
    let t = builtin();
    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    // Prompt tokens 1_000 + 20_000 + 30_000 + 50_000 = 101_000 > 100_000: upper tier,
    // even though uncached input alone is far below the threshold.
    let u = Usage {
        input: 1_000,
        cache_write_5m: 20_000,
        cache_write_1h: 30_000,
        cache_read: 50_000,
        output: 2_000,
        thinking: None,
    };
    // 1000*0.50 + 20000*0.625 + 30000*1.00 + 50000*0.05 + 2000*2.50
    // = 500 + 12_500 + 30_000 + 2_500 + 5_000 = 50_500 µ$ → $0.0505
    assert_eq!(turn_cost(haiku, &u), d("0.0505"));
}

#[test]
fn haiku_prompt_at_threshold_stays_on_base() {
    let t = builtin();
    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    let u = Usage {
        input: 100_000,
        output: 1_000,
        ..Usage::default()
    };
    // 100000*0.10 + 1000*0.50 = $0.0105
    assert_eq!(turn_cost(haiku, &u), d("0.0105"));
}

#[test]
fn override_file_replaces_model_entry() {
    let dir = Scratch::new("override");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        r#"{
          "models": {
            "claude-opus-5-5": {
              "base": { "input": "3", "output": "15", "cache_read": "0.3",
                        "cache_write_5m": "3.75", "cache_write_1h": "6" }
            },
            "my-local-model": {
              "base": { "input": "0", "output": "0", "cache_read": "0",
                        "cache_write_5m": "0", "cache_write_1h": "0" }
            }
          }
        }"#,
    )
    .unwrap();

    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    assert_eq!(opus.base.input, d("3"));
    assert_eq!(opus.base.output, d("15"));
    assert!(opus.long_prompt.is_none());
    // Entries the override does not name keep their built-in price.
    assert_eq!(t.lookup("claude-haiku-5-5").unwrap().base.input, d("0.10"));
    // New ids are added.
    assert!(t.lookup("my-local-model").is_some());
    // The table keeps the built-in date and source.
    assert_eq!(t.as_of, date(2026, 11, 7));
}

#[test]
fn absent_override_file_is_ignored() {
    let dir = Scratch::new("absent");
    let path = dir.0.join("prices.json");
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    assert_eq!(t.models.len(), 2);
}

#[test]
fn malformed_override_is_an_error() {
    let dir = Scratch::new("malformed");
    let path = dir.0.join("prices.json");
    fs::write(&path, r#"{ "models": { "x": { "base": {} } } }"#).unwrap();
    assert!(matches!(
        load_price_table(BUILTIN_PRICES, Some(&path)),
        Err(PriceError::Parse { .. })
    ));
}

#[test]
fn negative_rate_is_rejected() {
    let bad = r#"{ "as_of": "2026-11-07", "source": "s", "models": {
        "m": { "base": { "input": "-1", "output": "1", "cache_read": "1",
                         "cache_write_5m": "1", "cache_write_1h": "1" } } } }"#;
    assert!(matches!(
        load_price_table(bad, None),
        Err(PriceError::Invalid { .. })
    ));
}

#[test]
fn unknown_model_requires_override() {
    let t = builtin();
    assert!(t.lookup("x").is_none());
    match t.require("x") {
        Err(PriceError::Missing { model }) => assert_eq!(model, "x"),
        other => panic!("expected Missing, got {other:?}"),
    }
    let found: &ModelPrice = t.require("claude-opus-5-5").unwrap();
    assert_eq!(found.base.input, d("4.00"));
}

#[test]
fn table_is_stale_after_60_days() {
    let t = builtin();
    assert_eq!(t.as_of, date(2026, 11, 7));
    assert!(!t.is_stale(date(2026, 11, 7)));
    assert!(!t.is_stale(date(2027, 1, 6)));
    assert!(t.is_stale(date(2027, 1, 7)));
}
