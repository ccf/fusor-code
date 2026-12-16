use fusor_protocol::ProviderId::{Anthropic, Local, OpenAi, OpenRouter};
use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::Destination;

fn destination(provider: ProviderId, id: &str) -> Destination {
    Destination::of(&ModelRef {
        provider,
        model: id.to_owned(),
    })
}

#[test]
fn the_destination_is_the_provider_and_at_openrouter_the_vendor() {
    let opus = destination(Anthropic, "claude-opus-5-5");
    let luna = destination(OpenAi, "gpt-6-luna");
    assert_eq!(opus, destination(Anthropic, "claude-sonnet-5-5"));
    assert_ne!(opus, luna);
    for provider in [Anthropic, OpenAi, Local] {
        let direct = Destination::at(provider, "vendor/model");
        assert_eq!(direct.provider, provider);
        assert!(direct.vendor.is_empty());
    }

    let routed_opus = destination(OpenRouter, "anthropic/claude-opus-5.5");
    let routed_luna = destination(OpenRouter, "openai/gpt-6-luna");
    assert_eq!(routed_opus.provider, OpenRouter);
    assert_eq!(routed_opus.vendor, "anthropic");
    assert_eq!(routed_luna.vendor, "openai");
    assert_eq!(
        routed_opus,
        destination(OpenRouter, "anthropic/claude-haiku-5.5")
    );
    assert_ne!(routed_opus, routed_luna);
    for routed in [routed_opus, routed_luna] {
        assert_ne!(routed, opus);
        assert_ne!(routed, luna);
    }
    assert_eq!(
        Destination::at(OpenRouter, "vendor/family/model").vendor,
        "vendor"
    );
}

#[test]
fn a_latest_alias_has_its_vendors_destination() {
    assert_eq!(
        destination(OpenRouter, "~anthropic/claude-opus-5.5"),
        destination(OpenRouter, "anthropic/claude-opus-5.5")
    );
}

#[test]
fn an_openrouter_id_with_no_slash_has_the_empty_vendor() {
    let plain = destination(OpenRouter, "plain");
    assert!(plain.vendor.is_empty());
    assert_eq!(plain, destination(OpenRouter, "other"));
    assert_ne!(plain, destination(OpenRouter, "openai/gpt-6-luna"));
}
