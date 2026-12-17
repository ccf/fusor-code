//! The default pairing from the keys present (Ruling P10), the retired-model table and the
//! OpenRouter names of Claude models.

use std::collections::BTreeSet;

use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::models::{RETIRED, openrouter_claude, retired_replacement};
use fusor_provider::pairing::{FALLBACK_LABEL, default_pairing, pairings};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

fn keys(ids: &[ProviderId]) -> BTreeSet<ProviderId> {
    ids.iter().copied().collect()
}

fn mref(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.into(),
    }
}

#[test]
fn pairing_prefers_direct_then_openrouter_then_fallback() {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    // Both direct keys: Opus 5.5 with Luna, whatever else is present.
    for set in [&[Anthropic, OpenAi][..], &[Anthropic, OpenAi, OpenRouter]] {
        let p = default_pairing(&keys(set)).unwrap();
        assert_eq!(p.lead, mref(Anthropic, "claude-opus-5-5"), "{set:?}");
        assert_eq!(p.sidekick, mref(OpenAi, "gpt-6-luna"), "{set:?}");
        assert_eq!(p.label, None);
    }
    // Otherwise one OpenRouter key gives the same pair through OpenRouter, in its slugs.
    for set in [
        &[OpenRouter][..],
        &[Anthropic, OpenRouter],
        &[OpenAi, OpenRouter],
    ] {
        let p = default_pairing(&keys(set)).unwrap();
        assert_eq!(
            p.lead,
            mref(OpenRouter, "anthropic/claude-opus-5.5"),
            "{set:?}"
        );
        assert_eq!(p.sidekick, mref(OpenRouter, "openai/gpt-6-luna"), "{set:?}");
        assert_eq!(p.label, None);
    }
    // Otherwise an Anthropic key alone: Opus with Haiku, labelled.
    let p = default_pairing(&keys(&[Anthropic])).unwrap();
    assert_eq!(p.lead, mref(Anthropic, "claude-opus-5-5"));
    assert_eq!(p.sidekick, mref(Anthropic, "claude-haiku-5-5"));
    assert_eq!(p.label, Some(FALLBACK_LABEL));
    assert_eq!(FALLBACK_LABEL, "same-vendor fallback");

    // An OpenAI key alone is refused, naming the keys that work.
    let e = default_pairing(&keys(&[OpenAi])).unwrap_err().to_string();
    assert!(e.contains("OpenAI key alone"), "{e}");
    for var in ["ANTHROPIC_API_KEY", "OPENROUTER_API_KEY", "fusor setup"] {
        assert!(e.contains(var), "{var}: {e}");
    }
    // No key at all says so, and names them too.
    let e = default_pairing(&keys(&[])).unwrap_err().to_string();
    assert!(e.contains("no provider key"), "{e}");
    for var in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"] {
        assert!(e.contains(var), "{var}: {e}");
    }
}

#[test]
fn pairings_lists_every_pair_the_keys_can_run_and_the_default_first() {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    let direct = default_pairing(&keys(&[Anthropic, OpenAi])).unwrap();
    let router = default_pairing(&keys(&[OpenRouter])).unwrap();
    let fallback = default_pairing(&keys(&[Anthropic])).unwrap();
    for (set, expected) in [
        (vec![], vec![]),
        (vec![OpenAi], vec![]),
        (vec![Anthropic], vec![&fallback]),
        (vec![OpenRouter], vec![&router]),
        (vec![OpenAi, OpenRouter], vec![&router]),
        (vec![Anthropic, OpenRouter], vec![&router, &fallback]),
        (vec![Anthropic, OpenAi], vec![&direct, &fallback]),
        (
            vec![Anthropic, OpenAi, OpenRouter],
            vec![&direct, &router, &fallback],
        ),
    ] {
        let available = keys(&set);
        let all = pairings(&available);
        assert_eq!(
            all.first(),
            default_pairing(&available).ok().as_ref(),
            "{set:?}"
        );
        assert_eq!(all.iter().collect::<Vec<_>>(), expected, "{set:?}");
    }
}

#[test]
fn every_pairing_model_has_a_builtin_price() {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    let table = load_price_table(BUILTIN_PRICES, None).unwrap();
    for set in [&[Anthropic, OpenAi][..], &[OpenRouter], &[Anthropic]] {
        let p = default_pairing(&keys(set)).unwrap();
        for m in [&p.lead, &p.sidekick] {
            assert!(table.lookup_ref(m).is_some(), "{m} has no price");
        }
    }
}

#[test]
fn claude_ids_map_to_openrouter_slugs() {
    assert_eq!(
        openrouter_claude("claude-opus-5-5"),
        "anthropic/claude-opus-5.5"
    );
    assert_eq!(
        openrouter_claude("claude-haiku-5-5"),
        "anthropic/claude-haiku-5.5"
    );
    // An id without a two-part version keeps its form.
    assert_eq!(
        openrouter_claude("claude-mystery"),
        "anthropic/claude-mystery"
    );
    let table = load_price_table(BUILTIN_PRICES, None).unwrap();
    for id in ["claude-opus-5-5", "claude-haiku-5-5"] {
        let m = mref(ProviderId::OpenRouter, &openrouter_claude(id));
        assert!(table.lookup_ref(&m).is_some(), "{m} has no price");
    }
}

#[test]
fn every_family_of_retired_model_has_a_replacement() {
    for (old, new) in [
        ("claude-1.3", "claude-sonnet-5-5"),
        ("claude-instant-1.1", "claude-haiku-5-5"),
        ("claude-3-haiku-20240307", "claude-haiku-5-5"),
        ("claude-3-5-haiku-20241022", "claude-haiku-5-5"),
        ("claude-3-7-sonnet-20250219", "claude-sonnet-5-5"),
        ("claude-sonnet-4-20250514", "claude-sonnet-5-5"),
        ("claude-sonnet-4-5-20250929", "claude-sonnet-5-5"),
        ("claude-opus-4-20250514", "claude-opus-5-5"),
        ("claude-opus-4-1-20250805", "claude-opus-5-5"),
        ("anthropic:claude-opus-4-1-20250805", "claude-opus-5-5"),
    ] {
        assert_eq!(retired_replacement(old, &[]).as_deref(), Some(new), "{old}");
    }
    // Every replacement is itself a current model, never another retired one.
    for (_, new) in RETIRED {
        assert!(
            RETIRED.iter().all(|(old, _)| old != new),
            "{new} is retired"
        );
    }
}

#[test]
fn retired_models_name_a_replacement() {
    assert!(!RETIRED.is_empty());
    for (old, new) in RETIRED {
        assert_eq!(retired_replacement(old, &[]).as_deref(), Some(*new));
    }
    // A model the table does not list is replaced by the newest of its family the key
    // offers, when there is one.
    let offered = ["claude-haiku-5-5".to_owned(), "claude-opus-6-0".to_owned()];
    assert_eq!(
        retired_replacement("claude-opus-5-5", &offered).as_deref(),
        Some("claude-opus-6-0")
    );
    assert_eq!(
        retired_replacement(
            "anthropic/claude-opus-5.5",
            &["anthropic/claude-opus-6".into()]
        )
        .as_deref(),
        Some("anthropic/claude-opus-6")
    );
    assert_eq!(retired_replacement("gpt-6-luna", &offered), None);
    // Versions compare as numbers, not as text: 6-10 is newer than 6-9, 6.10 than 6.9.
    let offered = [
        "claude-opus-6-9".to_owned(),
        "claude-opus-6-10".to_owned(),
        "claude-opus-6-2".to_owned(),
    ];
    assert_eq!(
        retired_replacement("claude-opus-5-5", &offered).as_deref(),
        Some("claude-opus-6-10")
    );
    let offered = [
        "anthropic/claude-opus-6.10".to_owned(),
        "anthropic/claude-opus-6.9".to_owned(),
    ];
    assert_eq!(
        retired_replacement("anthropic/claude-opus-5.5", &offered).as_deref(),
        Some("anthropic/claude-opus-6.10")
    );
}
