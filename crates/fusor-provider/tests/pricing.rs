use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use fusor_protocol::{CacheTier, ProviderId, Usage};
use fusor_provider::cache::family;
use fusor_provider::pricing::{
    BUILTIN_PRICES, ModelPrice, PriceError, PriceTable, load_price_table, turn_cost,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use time::Date;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn builtin() -> PriceTable {
    load_price_table(BUILTIN_PRICES, None).unwrap()
}

#[test]
fn a_long_prompt_turn_is_priced_per_tier() {
    let t = builtin();
    let price = t.lookup("openai:gpt-6-luna").unwrap();
    let mut usage = Usage::with_write(CacheTier::M30, 200_000);
    usage.cache_writes.add(CacheTier::H12, 100_000);
    // The writes alone cross 272,000. 200,000 * 0.25 + 100,000 * 0.50 = 100,000 µ$.
    assert_eq!(turn_cost(price, &usage), d("0.10"));
}

#[test]
fn astra_sol_and_terra_price_the_whole_request_above_272000_prompt_tokens() {
    let table = builtin();
    // [30m, 12h] costs in USD. For example, with 30m writes Astra costs
    // 100,000*8 + 150,000*0.40 + 22,000*10 + 1,000*40 = 1,120,000 µ$ at the boundary.
    // One more write changes every rate to 16, 0.80, 20 and 60 respectively.
    for (id, at, above) in [
        (
            "openai:gpt-6.3-astra",
            ["1.12", "1.34"],
            ["2.22002", "2.66004"],
        ),
        (
            "openai:gpt-6.2-sol",
            ["0.28", "0.335"],
            ["0.555005", "0.66501"],
        ),
        (
            "openai:gpt-6.1-terra",
            ["0.14", "0.1675"],
            ["0.2775025", "0.332505"],
        ),
    ] {
        let price = table.require(id).unwrap();
        for (writes, [short, long]) in [(22_000, at), (22_001, above)] {
            for (tier, cost) in [(CacheTier::M30, short), (CacheTier::H12, long)] {
                let usage = Usage {
                    input: 100_000,
                    cache_read: 150_000,
                    output: 1_000,
                    ..Usage::with_write(tier, writes)
                };
                assert_eq!(
                    turn_cost(price, &usage),
                    d(cost),
                    "{id} {tier:?} {writes} writes"
                );
            }
        }
    }
}

#[test]
fn a_price_row_with_a_tier_outside_the_family_is_refused() {
    let bad = r#"{"as_of": "2026-11-11", "source": "s", "models": {
        "openai:gpt-6-luna": {"base": {"input":"1", "output":"2", "cache_read":"0",
            "cache_write":{"30m":"1", "12h":"2", "5m":"3"}}}}}"#;
    let err = load_price_table(bad, None).unwrap_err();
    assert!(err.to_string().contains("openai:gpt-6-luna"), "{err}");
    assert!(err.to_string().contains("5m"), "{err}");
}

#[test]
fn a_tier_named_twice_in_a_price_row_is_refused() {
    // Keep both occurrences in the JSON sent to the loader.
    let good = r#"{"input":"1","output":"2","cache_read":"0","cache_write":{"5m":"1","1h":"2"}}"#;
    let bad =
        r#"{"input":"1","output":"2","cache_read":"0","cache_write":{"5m":"1","1h":"2","5m":"0"}}"#;
    for (base, long) in [(good, bad), (bad, good)] {
        let file = format!(
            r#"{{"as_of":"2026-11-11","source":"s","models":{{
                "claude-haiku-5-5":{{"base":{base},"long_prompt":{{"threshold":1,"rates":{long}}}}}
            }}}}"#
        );
        let err = load_price_table(&file, None).unwrap_err().to_string();
        assert!(err.contains("claude-haiku-5-5"), "{err}");
        assert!(err.contains("duplicate") && err.contains("5m"), "{err}");
    }
}

#[test]
fn an_old_form_user_row_for_an_auto_only_model_still_loads() {
    let dir = Scratch::new("old-auto");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        r#"{"models": {
        "openrouter:other/model": {"base": {"input":"1", "output":"2", "cache_read":"0",
            "cache_write_5m":"1.25", "cache_write_1h":"2"}}}}"#,
    )
    .unwrap();
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    let price = t.lookup("openrouter:other/model").unwrap();
    // Even a pinned long intent in an old log resolves to the only tier.
    let usage: Usage = serde_json::from_str(
        r#"{"input":0, "output":0, "cache_read":0,
        "cache_write_5m":0, "cache_write_1h":1000000}"#,
    )
    .unwrap();
    assert_eq!(turn_cost(price, &usage), d("1.25"));
}

#[test]
fn an_unused_legacy_rate_is_still_checked() {
    let id = "openrouter:other/model";
    for (rate, reason) in [("10000.000001", "above"), ("-1", "negative")] {
        let file = json!({"as_of":"2026-11-11", "source":"s", "models":{
            (id):{"base":{"input":"1", "output":"2", "cache_read":"0",
                "cache_write_5m":"1.25", "cache_write_1h":rate}}
        }});
        let err = load_price_table(&file.to_string(), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains(id) && err.contains(reason), "{err}");
    }
}

#[test]
fn every_bundled_model_has_a_rate_for_each_tier_of_its_family() {
    #[derive(Deserialize)]
    struct File {
        models: BTreeMap<String, Row>,
    }
    #[derive(Deserialize)]
    struct Row {
        base: Block,
        long_prompt: Option<LongPrompt>,
    }
    #[derive(Deserialize)]
    struct LongPrompt {
        rates: Block,
    }
    #[derive(Deserialize)]
    struct Block {
        #[serde(deserialize_with = "write_entries")]
        cache_write: Vec<(CacheTier, String)>,
    }

    // Read the original entries, including duplicates that a JSON Value would collapse.
    fn write_entries<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<(CacheTier, String)>, D::Error> {
        struct Entries;
        impl<'de> serde::de::Visitor<'de> for Entries {
            type Value = Vec<(CacheTier, String)>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of cache write rates")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(entries)
            }
        }
        d.deserialize_map(Entries)
    }

    let file: File = serde_json::from_str(BUILTIN_PRICES).unwrap();
    let table = builtin();
    for (id, model) in &table.models {
        let (provider, name) = id.split_once(':').unwrap_or(("anthropic", id));
        let provider = ProviderId::ALL
            .into_iter()
            .find(|p| p.as_str() == provider)
            .unwrap();
        let tiers = family(provider, name).tiers();
        let row = &file.models[id];
        let mut blocks = vec![(&model.base, &row.base)];
        if let Some((_, long)) = &model.long_prompt {
            blocks.push((long, &row.long_prompt.as_ref().unwrap().rates));
        }
        for (rates, block) in blocks {
            assert_eq!(rates.cache_write.len(), tiers.len(), "{id}");
            assert_eq!(block.cache_write.len(), tiers.len(), "{id}");
            for tier in tiers {
                let (_, raw) = block.cache_write.iter().find(|(t, _)| t == tier).unwrap();
                assert_eq!(rates.cache_write[tier], d(raw), "{id} {tier:?}");
            }
        }
    }
}

#[test]
fn a_replayed_tier_outside_the_family_is_priced_at_the_highest_write_rate() {
    let t = builtin();
    let price = t.lookup("claude-opus-5-5").unwrap();
    let usage = Usage::with_write(CacheTier::M30, 1_000_000);
    assert_eq!(turn_cost(price, &usage), d("8.00"));
}

#[test]
fn long_prompt_rates_cannot_omit_a_tier_or_mix_write_formats() {
    let id = "openrouter:~openai/gpt-6-luna";
    let base =
        json!({"input":"1", "output":"1", "cache_read":"1", "cache_write":{"30m":"1","12h":"2"}});
    for mut rates in [
        json!({"cache_write":{"30m":"1"}}),
        json!({"cache_write":{"30m":"1","12h":"2","auto":"1"}}),
        json!({"cache_write":{"30m":"1","12h":"2"}, "cache_write_1h":"2"}),
        json!({"cache_write_5m":"1"}),
    ] {
        for key in ["input", "output", "cache_read"] {
            rates[key] = json!("2");
        }
        let bad = json!({"as_of":"2026-11-11", "source":"s", "models":{
            (id):{"base":base, "long_prompt":{"threshold":1, "rates":rates}}
        }});
        let err = load_price_table(&bad.to_string(), None).unwrap_err();
        assert!(err.to_string().contains(id), "{err}");
        assert!(err.to_string().contains("cache_write"), "{err}");
    }
}

#[test]
fn an_unknown_providers_auto_rate_defaults_to_input_unless_explicit() {
    let table = r#"{"as_of":"2026-11-11","source":"s","models":{
        "other:gpt-6-luna":{
            "base":{"input":"2","output":"1","cache_read":"1"},
            "long_prompt":{"threshold":1000000,"rates":{"input":"3","output":"2","cache_read":"2",
                "cache_write":{"auto":"0"}}}
        }
    }}"#;
    let t = load_price_table(table, None).unwrap();
    let price = t.lookup("other:gpt-6-luna").unwrap();
    assert_eq!(
        turn_cost(price, &Usage::with_write(CacheTier::Auto, 1_000_000)),
        d("2")
    );
    assert_eq!(
        turn_cost(price, &Usage::with_write(CacheTier::Auto, 1_000_001)),
        d("0")
    );
}

fn date(y: i32, m: u8, day: u8) -> Date {
    Date::from_calendar_date(y, m.try_into().unwrap(), day).unwrap()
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
fn golden_price_date_display() {
    for (date, expected) in [
        ("2024-02-29", "2024-02-29"),
        ("2026-1-2", "2026-01-02"),
        ("7-8-9", "0007-08-09"),
        (" +2000 - 2 - 3 ", "2000-02-03"),
    ] {
        let file = json!({"as_of": date, "source": "s", "models": {}});
        let table = load_price_table(&file.to_string(), None).unwrap();
        assert_eq!(table.as_of.to_string(), expected);
    }
}

#[test]
fn builtin_table_has_the_dated_source_and_exact_rates() {
    let t = builtin();
    assert_eq!(t.as_of, date(2026, 11, 11));
    assert_eq!(
        t.source,
        "https://platform.claude.com/docs/en/about-claude/pricing"
    );
    assert_eq!(t.models.len(), 12);

    let opus = t.lookup("claude-opus-5-5").unwrap();
    assert_eq!(opus.base.input, d("4.00"));
    assert_eq!(opus.base.output, d("20.00"));
    assert_eq!(opus.base.cache_read, d("0.20"));
    assert_eq!(opus.base.cache_write[&CacheTier::M5], d("5.00"));
    assert_eq!(opus.base.cache_write[&CacheTier::H1], d("8.00"));
    assert!(opus.long_prompt.is_none());

    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    assert_eq!(haiku.base.input, d("0.10"));
    assert_eq!(haiku.base.output, d("0.50"));
    assert_eq!(haiku.base.cache_read, d("0.01"));
    assert_eq!(haiku.base.cache_write[&CacheTier::M5], d("0.125"));
    assert_eq!(haiku.base.cache_write[&CacheTier::H1], d("0.20"));
    let (threshold, tier) = haiku.long_prompt.as_ref().unwrap();
    assert_eq!(*threshold, 100_000);
    assert_eq!(tier.input, d("0.50"));
    assert_eq!(tier.output, d("2.50"));
    assert_eq!(tier.cache_read, d("0.05"));
    assert_eq!(tier.cache_write[&CacheTier::M5], d("0.625"));
    assert_eq!(tier.cache_write[&CacheTier::H1], d("1.00"));

    // OpenRouter passes the upstream's price through: its rows match the direct ones.
    for (via, direct) in [
        ("openrouter:anthropic/claude-opus-5.5", "claude-opus-5-5"),
        ("openrouter:anthropic/claude-haiku-5.5", "claude-haiku-5-5"),
        ("openrouter:openai/gpt-6-luna", "openai:gpt-6-luna"),
    ] {
        let (a, b) = (t.lookup(via).unwrap(), t.lookup(direct).unwrap());
        assert_eq!(a, b, "{via}");
    }

    // (model, input, output, cache read, 5m write, 1h write); none has a long-prompt tier.
    for (id, input, output, read, w5, w1) in [
        ("claude-sonnet-5-5", "2.00", "10.00", "0.10", "2.50", "4.00"),
        (
            "claude-fable-5-2",
            "8.00",
            "40.00",
            "0.20",
            "10.00",
            "16.00",
        ),
        (
            "claude-fable-5-1",
            "10.00",
            "50.00",
            "0.25",
            "12.50",
            "20.00",
        ),
    ] {
        let p = t.lookup(id).unwrap();
        assert_eq!(p.base.input, d(input), "{id}");
        assert_eq!(p.base.output, d(output), "{id}");
        assert_eq!(p.base.cache_read, d(read), "{id}");
        assert_eq!(p.base.cache_write[&CacheTier::M5], d(w5), "{id}");
        assert_eq!(p.base.cache_write[&CacheTier::H1], d(w1), "{id}");
        assert!(p.long_prompt.is_none(), "{id}");
    }
}

#[test]
fn opus_turn_cost_matches_hand_computed() {
    let t = builtin();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let u = Usage {
        input: 2_000,
        cache_read: 80_000,
        output: 3_000,
        ..Usage::with_write(CacheTier::H1, 10_000)
    };
    // = 2000*4 + 10000*8 + 80000*0.20 + 3000*20 = 164_000 µ$ → $0.164
    assert_eq!(turn_cost(opus, &u), d("0.164"));
}

#[test]
fn opus_cache_write_5m_is_priced() {
    let t = builtin();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let u = Usage::with_write(CacheTier::M5, 1_000_000);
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
    let mut u = Usage {
        input: 1_000,
        cache_read: 50_000,
        output: 2_000,
        ..Usage::with_write(CacheTier::M5, 20_000)
    };
    u.cache_writes.add(CacheTier::H1, 30_000);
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
    assert_eq!(t.as_of, date(2026, 11, 11));
}

#[test]
fn absent_override_file_is_ignored() {
    let dir = Scratch::new("absent");
    let path = dir.0.join("prices.json");
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    assert_eq!(t, builtin());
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
    assert_eq!(t.as_of, date(2026, 11, 11));
    assert!(!t.is_stale(date(2026, 11, 11)));
    assert!(!t.is_stale(date(2027, 1, 10)));
    assert!(t.is_stale(date(2027, 1, 11)));
}

fn rates_json(rate: &str) -> String {
    format!(
        r#"{{ "input": {rate}, "output": {rate}, "cache_read": {rate},
             "cache_write_5m": {rate}, "cache_write_1h": {rate} }}"#
    )
}

fn table_with_rate(rate: &str) -> String {
    format!(
        r#"{{ "as_of": "2026-11-07", "source": "s", "models": {{ "m": {{ "base": {} }} }} }}"#,
        rates_json(rate)
    )
}

#[test]
fn rate_above_ceiling_is_rejected() {
    let bad = table_with_rate(r#""100000000000000000000""#);
    assert!(matches!(
        load_price_table(&bad, None),
        Err(PriceError::Invalid { .. })
    ));
    let just_over = table_with_rate(r#""10000.000001""#);
    assert!(matches!(
        load_price_table(&just_over, None),
        Err(PriceError::Invalid { .. })
    ));
}

#[test]
fn turn_cost_at_ceiling_rate_and_max_tokens_does_not_panic() {
    let t = load_price_table(&table_with_rate(r#""10000""#), None).unwrap();
    let price = t.lookup("m").unwrap();
    let mut u = Usage {
        input: u64::MAX,
        cache_read: u64::MAX,
        output: u64::MAX,
        thinking: Some(u64::MAX),
        ..Usage::with_write(CacheTier::M5, u64::MAX)
    };
    u.cache_writes.add(CacheTier::H1, u64::MAX);
    // 5 * u64::MAX tokens * $10,000 per million = u64::MAX * 5 / 100.
    let expected = Decimal::from(u64::MAX) * Decimal::from(5) / Decimal::from(100);
    assert_eq!(turn_cost(price, &u), expected);
}

#[test]
fn unquoted_number_rate_is_rejected() {
    let dir = Scratch::new("unquoted");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        format!(
            r#"{{ "models": {{ "m": {{ "base": {} }} }} }}"#,
            rates_json("0.125")
        ),
    )
    .unwrap();
    assert!(matches!(
        load_price_table(BUILTIN_PRICES, Some(&path)),
        Err(PriceError::Parse { .. })
    ));
    assert!(matches!(
        load_price_table(&table_with_rate("1"), None),
        Err(PriceError::Parse { .. })
    ));
}

#[test]
fn thinking_count_does_not_change_cost() {
    let t = builtin();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let u = Usage {
        input: 2_000,
        output: 3_000,
        ..Usage::default()
    };
    let with_thinking = Usage {
        thinking: Some(1_500),
        ..u
    };
    assert_eq!(turn_cost(opus, &with_thinking), turn_cost(opus, &u));
    assert_eq!(turn_cost(opus, &with_thinking), d("0.068"));
}

#[test]
fn override_long_prompt_tier_applies_above_its_threshold() {
    let dir = Scratch::new("override-tier");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        format!(
            r#"{{ "models": {{ "claude-opus-5-5": {{
                "base": {},
                "long_prompt": {{ "threshold": 1000, "rates": {} }} }} }} }}"#,
            rates_json(r#""1""#),
            rates_json(r#""2""#)
        ),
    )
    .unwrap();
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    let opus = t.lookup("claude-opus-5-5").unwrap();
    let at = Usage {
        input: 1_000,
        output: 1_000_000,
        ..Usage::default()
    };
    // 1000*1 + 1_000_000*1 = 1_001_000 µ$
    assert_eq!(turn_cost(opus, &at), d("1.001"));
    let above = Usage { input: 1_001, ..at };
    // 1001*2 + 1_000_000*2 = 2_002_002 µ$
    assert_eq!(turn_cost(opus, &above), d("2.002002"));
}

#[test]
fn override_path_that_is_a_directory_is_an_io_error() {
    let dir = Scratch::new("dir");
    assert!(matches!(
        load_price_table(BUILTIN_PRICES, Some(&dir.0)),
        Err(PriceError::Io { .. })
    ));
}

#[test]
fn override_with_table_fields_says_only_models_allowed() {
    let dir = Scratch::new("as-of");
    let path = dir.0.join("prices.json");
    fs::write(&path, r#"{ "as_of": "2027-01-01", "models": {} }"#).unwrap();
    let err = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap_err();
    assert!(matches!(err, PriceError::Parse { .. }));
    let msg = err.to_string();
    assert!(
        msg.contains("an override file may contain only `models`"),
        "{msg}"
    );
}

#[test]
fn haiku_turn_cost_at_max_tokens_does_not_panic_and_uses_the_tier() {
    let t = builtin();
    let haiku = t.lookup("claude-haiku-5-5").unwrap();
    let mut u = Usage {
        input: u64::MAX,
        cache_read: u64::MAX,
        output: u64::MAX,
        thinking: None,
        ..Usage::with_write(CacheTier::M5, u64::MAX)
    };
    u.cache_writes.add(CacheTier::H1, u64::MAX);
    // Tier rates 0.50 + 0.625 + 1.00 + 0.05 + 2.50 = 4.675 per million.
    let expected = Decimal::from(u64::MAX) * d("4.675") / Decimal::from(1_000_000);
    assert_eq!(turn_cost(haiku, &u), expected);
}

#[test]
fn override_with_duplicate_models_key_is_an_error() {
    let dir = Scratch::new("dup-models");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        format!(
            r#"{{ "models": {{ "claude-opus-5-5": {{ "base": {} }} }}, "models": {{}} }}"#,
            rates_json(r#""1""#)
        ),
    )
    .unwrap();
    let err = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap_err();
    assert!(matches!(err, PriceError::Parse { .. }), "{err:?}");
    assert!(err.to_string().contains("duplicate"), "{err}");
}

#[test]
fn override_error_inside_models_carries_a_position() {
    let dir = Scratch::new("position");
    let path = dir.0.join("prices.json");
    fs::write(
        &path,
        format!(
            "{{\n  \"models\": {{\n    \"m\": {{ \"base\": {} }}\n  }}\n}}\n",
            rates_json("0.125")
        ),
    )
    .unwrap();
    let err = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap_err();
    assert!(matches!(err, PriceError::Parse { .. }), "{err:?}");
    assert!(err.to_string().contains("line"), "{err}");
}

#[test]
fn prices_key_by_provider_and_bare_means_anthropic() {
    use fusor_protocol::{ModelRef, ProviderId};
    let r = |provider, model: &str| ModelRef {
        provider,
        model: model.into(),
    };
    let rate = |input: &str| {
        format!(
            r#"{{ "base": {{ "input": "{input}", "output": "1", "cache_read": "1",
                    "cache_write_5m": "1", "cache_write_1h": "1" }} }}"#
        )
    };
    let table = format!(
        r#"{{ "as_of": "2026-11-11", "source": "s", "models": {{
            "claude-opus-5-5": {}, "openai:gpt-6-luna": {}, "gpt-bare": {},
            "anthropic:claude-haiku-5-5": {} }} }}"#,
        rate("4"),
        rate("2"),
        rate("3"),
        rate("1")
    );
    let t = load_price_table(&table, None).unwrap();
    // A bare key is Anthropic's.
    let opus = r(ProviderId::Anthropic, "claude-opus-5-5");
    assert_eq!(t.lookup_ref(&opus).unwrap().base.input, d("4"));
    assert!(
        t.lookup_ref(&r(ProviderId::OpenAi, "claude-opus-5-5"))
            .is_none()
    );
    assert!(t.lookup_ref(&r(ProviderId::OpenAi, "gpt-bare")).is_none());
    // A prefixed key is that provider's.
    let luna = r(ProviderId::OpenAi, "gpt-6-luna");
    assert_eq!(t.lookup_ref(&luna).unwrap().base.input, d("2"));
    assert!(
        t.lookup_ref(&r(ProviderId::OpenRouter, "gpt-6-luna"))
            .is_none()
    );
    assert_eq!(
        t.lookup_ref(&r(ProviderId::Anthropic, "claude-haiku-5-5"))
            .unwrap()
            .base
            .input,
        d("1")
    );
    // `require_ref` names the model in its `provider:model` form.
    match t.require_ref(&r(ProviderId::OpenRouter, "openai/gpt-6-luna")) {
        Err(PriceError::Missing { model }) => assert_eq!(model, "openrouter:openai/gpt-6-luna"),
        other => panic!("expected Missing, got {other:?}"),
    }
    assert!(t.require_ref(&luna).is_ok());
    // The built-in rows still price Anthropic models.
    let b = builtin();
    assert_eq!(b.require_ref(&opus).unwrap().base.input, d("4.00"));
}

#[test]
fn an_anthropic_id_containing_a_colon_requires_its_exact_qualified_price() {
    let mut table = builtin();
    let model = fusor_protocol::ModelRef {
        provider: ProviderId::Anthropic,
        model: "openai:gpt-6.3-astra".into(),
    };
    assert!(table.lookup(&model.model).is_some());
    assert!(matches!(
        table.require_ref(&model),
        Err(PriceError::Missing { model }) if model == "anthropic:openai:gpt-6.3-astra"
    ));

    let custom = table.require("claude-opus-5-5").unwrap().clone();
    table.models.insert(model.to_string(), custom.clone());
    assert_eq!(table.lookup_ref(&model), Some(&custom));
}

#[test]
fn every_builtin_model_has_a_context_window() {
    let t = builtin();
    for (model, p) in &t.models {
        // GPT models have 1,050,000 tokens and Claude models have 1,000,000 on either route.
        let want = if model.starts_with("openai:") || model.starts_with("openrouter:openai/") {
            1_050_000
        } else {
            1_000_000
        };
        assert_eq!(p.context_window, Some(want), "{model}");
    }
}

#[test]
fn an_override_may_set_or_omit_the_context_window() {
    let s = Scratch::new("window");
    let path = s.0.join("prices.json");
    let rates = r#"{"input": "1", "output": "1", "cache_read": "1", "cache_write_5m": "1", "cache_write_1h": "1"}"#;
    fs::write(
        &path,
        format!(
            r#"{{"models": {{"openai:gpt-x": {{"base": {rates}, "context_window": 400000}},
                "openai:gpt-y": {{"base": {rates}}}}}}}"#
        ),
    )
    .unwrap();
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    assert_eq!(t.models["openai:gpt-x"].context_window, Some(400_000));
    assert_eq!(t.models["openai:gpt-y"].context_window, None);
}

#[test]
fn overriding_rates_keeps_the_bundled_window_for_the_same_reference() {
    let s = Scratch::new("bundled-window");
    let path = s.0.join("prices.json");
    let rates = json!({"input":"1", "output":"1", "cache_read":"1",
                       "cache_write_5m":"1", "cache_write_1h":"1"});
    let file = json!({"models": {
        "openai:gpt-6.3-astra": {"base": rates},
        "openrouter:openai/gpt-6-luna": {"base": rates},
        "openai:gpt-6-luna": {"base": rates, "context_window": 400_000},
        "claude-opus-5-5": {"base": rates},
        "claude-haiku-5-5": {"base": rates, "context_window": 200_000},
        "anthropic:claude-haiku-5-5": {"base": rates},
        "claude-fable-5-1": {"base": rates},
        "openai:claude-opus-5-5": {"base": rates}
    }});
    fs::write(&path, file.to_string()).unwrap();
    let t = load_price_table(BUILTIN_PRICES, Some(&path)).unwrap();
    for (id, window) in [
        ("openai:gpt-6.3-astra", Some(1_050_000)),
        ("openrouter:openai/gpt-6-luna", Some(1_050_000)),
        ("openai:gpt-6-luna", Some(400_000)),
        ("claude-opus-5-5", Some(1_000_000)),
        ("claude-haiku-5-5", Some(200_000)),
        ("anthropic:claude-haiku-5-5", Some(1_000_000)),
        ("claude-fable-5-1", None),
        ("openai:claude-opus-5-5", None),
    ] {
        let price = t.require(id).unwrap();
        assert_eq!(price.base.input, d("1"), "{id}");
        assert!(price.long_prompt.is_none(), "{id}");
        assert_eq!(price.context_window, window, "{id}");
    }
}
