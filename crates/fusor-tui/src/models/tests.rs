use std::collections::HashSet;

use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

use super::{NAMES, name};

fn model(provider: ProviderId, id: &str) -> ModelRef {
    ModelRef {
        provider,
        model: id.to_owned(),
    }
}

#[test]
fn a_model_with_no_name_row_shows_its_id() {
    use ProviderId::{Anthropic, OpenAi};

    assert_eq!(name(&model(Anthropic, "claude-opus-5-5")), "Opus 5.5");
    assert_eq!(
        name(&model(Anthropic, "claude-unknown-9")),
        "claude-unknown-9"
    );
    assert_eq!(name(&model(OpenAi, "claude-opus-5-5")), "claude-opus-5-5");
}

#[test]
fn every_name_row_has_a_bundled_price_row() {
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    for &(provider, id, _) in NAMES {
        let reference = model(provider, id);
        assert!(prices.lookup_ref(&reference).is_some(), "{reference}");
    }
}

#[test]
fn the_names_table_has_no_duplicate_ids() {
    let mut seen = HashSet::new();
    for &(provider, id, _) in NAMES {
        assert!(seen.insert((provider, id)), "duplicate {provider}:{id}");
    }
}
