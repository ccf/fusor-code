//! The default pairing from the keys present (Ruling P10), the retired-model table and the
//! OpenRouter names of Claude models.

use std::collections::BTreeSet;

use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::models::{RETIRED, openrouter_claude, retired_replacement};
use fusor_provider::pairing::{FALLBACK_LABEL, PlanModels, default_pairing, pairings, suggest};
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

const OPUS: &str = "anthropic:claude-opus-5-5";
const HAIKU: &str = "anthropic:claude-haiku-5-5";
const ASTRA: &str = "openai:gpt-6.3-astra";
const SOL: &str = "openai:gpt-6.2-sol";
const TERRA: &str = "openai:gpt-6.1-terra";
const LUNA: &str = "openai:gpt-6-luna";
const ROUTED_OPUS: &str = "openrouter:anthropic/claude-opus-5.5";
const ROUTED_LUNA: &str = "openrouter:openai/gpt-6-luna";

fn suggested(ids: &[ProviderId], plan: PlanModels<'_>) -> Option<(String, Option<String>)> {
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    suggest(&keys(ids), plan, &prices)
        .map(|s| (s.lead.to_string(), s.sidekick.map(|m| m.to_string())))
}

fn some(lead: &str, sidekick: Option<&str>) -> Option<(String, Option<String>)> {
    Some((lead.into(), sidekick.map(Into::into)))
}

/// A plan's list holds the bare IDs of these models.
fn list(models: &[&str]) -> Vec<String> {
    let id = |m: &&str| m.strip_prefix("openai:").unwrap().to_owned();
    models.iter().map(id).collect()
}

#[test]
fn every_row_of_the_access_table_gets_its_suggestion() {
    use PlanModels::{Listed, Unused};
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    let all = list(&[ASTRA, SOL, TERRA, LUNA]);
    for (ids, plan, lead, sidekick) in [
        (&[Anthropic, OpenAi][..], Unused, OPUS, LUNA),
        (&[Anthropic], Unused, OPUS, HAIKU),
        (&[OpenAi], Unused, ASTRA, TERRA),
        (&[OpenAi], Listed(&all), ASTRA, TERRA),
        (&[Anthropic, OpenAi], Listed(&all), OPUS, LUNA),
        (&[OpenRouter], Unused, ROUTED_OPUS, ROUTED_LUNA),
        // Overlapping access keeps the order of the default pairings.
        (&[Anthropic, OpenAi, OpenRouter], Unused, OPUS, LUNA),
        (&[Anthropic, OpenRouter], Unused, ROUTED_OPUS, ROUTED_LUNA),
        (
            &[OpenAi, OpenRouter],
            Listed(&all),
            ROUTED_OPUS,
            ROUTED_LUNA,
        ),
    ] {
        assert_eq!(
            suggested(ids, plan),
            some(lead, Some(sidekick)),
            "{ids:?} {plan:?}"
        );
    }
    assert_eq!(suggested(&[], Unused), None);
}

#[test]
fn openai_alone_takes_the_first_listed_model_for_each_role() {
    for (models, lead, sidekick) in [
        (&[SOL, TERRA][..], SOL, Some(TERRA)),
        (&[LUNA, ASTRA], ASTRA, Some(LUNA)),
        (&[SOL, LUNA], SOL, Some(LUNA)),
        (&[ASTRA], ASTRA, None),
        (&[TERRA, LUNA], TERRA, None),
    ] {
        let models = list(models);
        assert_eq!(
            suggested(&[ProviderId::OpenAi], PlanModels::Listed(&models)),
            some(lead, sidekick),
            "{models:?}"
        );
    }
}

#[test]
fn a_plan_without_luna_suggests_opus_with_terra_or_opus_alone() {
    use ProviderId::{Anthropic, OpenAi};
    for (models, sidekick) in [
        (&[ASTRA, TERRA][..], Some(TERRA)),
        (&[ASTRA, SOL], None),
        (&[], None),
    ] {
        let models = list(models);
        assert_eq!(
            suggested(&[Anthropic, OpenAi], PlanModels::Listed(&models)),
            some(OPUS, sidekick),
            "{models:?}"
        );
    }
}

#[test]
fn a_plan_with_only_luna_suggests_it_as_a_solo_lead() {
    let models = list(&[LUNA]);
    assert_eq!(
        suggested(&[ProviderId::OpenAi], PlanModels::Listed(&models)),
        some(LUNA, None)
    );
}

#[test]
fn an_empty_or_failed_plan_list_suggests_nothing() {
    use PlanModels::{Failed, Listed};
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    let other = ["other".to_owned()];
    for plan in [Listed(&[]), Listed(&other), Failed] {
        assert_eq!(suggested(&[OpenAi], plan), None, "{plan:?}");
    }
    // A failed check says nothing about Luna, so it is no reason to suggest Opus alone.
    assert_eq!(suggested(&[Anthropic, OpenAi], Failed), None);
    assert_eq!(suggested(&[Anthropic, OpenAi, OpenRouter], Failed), None);
    // This pair would not have used the plan.
    assert_eq!(
        suggested(&[OpenAi, OpenRouter], Failed),
        some(ROUTED_OPUS, Some(ROUTED_LUNA))
    );
}

#[test]
fn a_gap_in_a_plan_is_never_filled_by_a_key() {
    use ProviderId::{Anthropic, OpenAi, OpenRouter};
    // Neither an OpenRouter route to Luna nor Haiku on the Anthropic key stands in.
    for (models, sidekick) in [(&[TERRA][..], Some(TERRA)), (&[ASTRA], None)] {
        let models = list(models);
        assert_eq!(
            suggested(
                &[Anthropic, OpenAi, OpenRouter],
                PlanModels::Listed(&models)
            ),
            some(OPUS, sidekick)
        );
    }
}

#[test]
fn a_model_without_a_price_is_not_suggested() {
    let mut prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    prices.models.remove(ASTRA);
    prices.models.remove(TERRA);
    let s = suggest(&keys(&[ProviderId::OpenAi]), PlanModels::Unused, &prices).unwrap();
    assert_eq!(s.lead.to_string(), SOL);
    assert_eq!(s.sidekick.unwrap().to_string(), LUNA);
}
