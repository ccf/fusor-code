//! Model references: `provider:model`, and the bare names that keep working (Ruling P1).

use fusor_protocol::{Effort, ModelRef, ProviderId};
use fusor_provider::catalogue::{self, MODELS, Tier};
use fusor_provider::models::parse_model_ref;
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use fusor_provider::{ModelRequest, anthropic, cache, openai, openrouter};

fn none(_: &str) -> Option<String> {
    None
}

fn mref(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.into(),
    }
}

fn check_max_effort(model: &ModelRef, highest: Effort) {
    let req = ModelRequest {
        model: model.model.clone(),
        system: vec![],
        messages: vec![],
        origins: vec![],
        tools: vec![],
        max_tokens: 1_000,
        effort: Effort::Max,
        cache_intent: cache::default_intent(model),
        session_key: None,
    };
    let expected = serde_json::json!(highest);
    assert_eq!(
        openai::effort_for(&req.model, req.effort),
        expected,
        "{model}"
    );
    let (body, field) = match model.provider {
        ProviderId::Anthropic => (anthropic::build_body(&req), "output_config"),
        ProviderId::OpenAi => (openai::build_body(&req), "reasoning"),
        ProviderId::OpenRouter => (openrouter::build_body(&req, false), "reasoning"),
        ProviderId::Local => panic!("unexpected catalogue model {model}"),
    };
    assert_eq!(body["model"], req.model, "{model}");
    assert_eq!(body[field]["effort"], expected, "{model}");
}

#[test]
fn the_catalogue_has_explicit_names_efforts_and_priced_routes_in_tier_order() {
    use Tier::{Lead, Sidekick};

    assert_eq!(
        MODELS.iter().map(|m| (m.tier, m.name)).collect::<Vec<_>>(),
        [
            (Lead, "Fable 5.2"),
            (Lead, "GPT-6.3 Astra"),
            (Lead, "Opus 5.5"),
            (Lead, "GPT-6.2 Sol"),
            (Sidekick, "Sonnet 5.5"),
            (Sidekick, "GPT-6.1 Terra"),
            (Sidekick, "Haiku 5.5"),
            (Sidekick, "GPT-6 Luna"),
        ]
    );
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let mut routes = Vec::new();
    for row in MODELS {
        assert!(!row.description.is_empty());
        assert!(!row.aliases.is_empty());
        for &alias in row.aliases {
            let target = mref(row.direct.0, row.direct.1);
            assert_eq!(parse_model_ref(alias, &none).unwrap(), target, "{alias}");
            assert_eq!(parse_model_ref(&target.to_string(), &none).unwrap(), target);
        }
        for (provider, id) in row.references() {
            let model = mref(provider, id);
            assert!(
                prices.require_ref(&model).unwrap().context_window.is_some(),
                "{model}"
            );
            let listed = catalogue::find(provider, id).unwrap();
            assert_eq!(listed.name, row.name);
            assert_ne!(listed.name, id);
            assert_eq!(listed.highest_effort, Effort::Max, "{model}");
            check_max_effort(&model, row.highest_effort);
            if provider == ProviderId::OpenRouter {
                routes.push(id);
            }
        }
    }
    assert_eq!(
        routes,
        [
            "anthropic/claude-opus-5.5",
            "anthropic/claude-haiku-5.5",
            "openai/gpt-6-luna"
        ]
    );
    assert!(catalogue::find(ProviderId::OpenAi, "gpt-6-sol").is_none());
}

#[test]
fn parses_provider_prefixed_and_bare_models() {
    let parse = |s: &str| parse_model_ref(s, &none);
    assert_eq!(
        parse("openai:gpt-6-luna").unwrap(),
        mref(ProviderId::OpenAi, "gpt-6-luna")
    );
    assert_eq!(
        parse("openrouter:openai/gpt-6-luna").unwrap(),
        mref(ProviderId::OpenRouter, "openai/gpt-6-luna")
    );
    assert_eq!(
        parse("anthropic:claude-haiku-5-5").unwrap(),
        mref(ProviderId::Anthropic, "claude-haiku-5-5")
    );
    // Claude aliases resolve to Anthropic models.
    assert_eq!(
        parse("opus").unwrap(),
        mref(ProviderId::Anthropic, "claude-opus-5-5")
    );
    assert_eq!(
        parse("anthropic:haiku").unwrap(),
        mref(ProviderId::Anthropic, "claude-haiku-5-5")
    );
    // An alias's override variable still redirects it.
    let env = |v: &str| (v == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "claude-opus-5-1".to_owned());
    assert_eq!(
        parse_model_ref("opus", &env).unwrap(),
        mref(ProviderId::Anthropic, "claude-opus-5-1")
    );
    // A bare `claude-*` name is Anthropic, a bare `gpt-*` name is OpenAI.
    assert_eq!(
        parse("claude-opus-5-5").unwrap(),
        mref(ProviderId::Anthropic, "claude-opus-5-5")
    );
    assert_eq!(
        parse("claude-opus-5-5[1m]").unwrap(),
        mref(ProviderId::Anthropic, "claude-opus-5-5")
    );
    assert_eq!(
        parse("gpt-6-luna").unwrap(),
        mref(ProviderId::OpenAi, "gpt-6-luna")
    );
    // Any other bare name is an error that names the form.
    let err = parse("llama-3").unwrap_err().to_string();
    assert!(err.contains("llama-3"), "{err}");
    assert!(err.contains("provider:model"), "{err}");
    // So is an unknown provider, or a provider with no model.
    let err = parse("acme:llama-3").unwrap_err().to_string();
    assert!(err.contains("acme"), "{err}");
    assert!(err.contains("anthropic, openai, openrouter"), "{err}");
    assert!(parse("openai:").is_err());
}

#[test]
fn gpt_aliases_resolve_only_at_openai() {
    for (alias, id) in [
        ("astra", "gpt-6.3-astra"),
        ("sol", "gpt-6.2-sol"),
        ("terra", "gpt-6.1-terra"),
        ("luna", "gpt-6-luna"),
    ] {
        for s in [alias.to_owned(), format!("openai:{alias}")] {
            let m = parse_model_ref(&s, &|_| panic!("unexpected override for {s}")).unwrap();
            assert_eq!(m, mref(ProviderId::OpenAi, id));
        }
    }
    // A name from a different provider remains a literal id at the named provider.
    for (provider, name) in [
        (ProviderId::OpenAi, "opus"),
        (ProviderId::Anthropic, "astra"),
        (ProviderId::OpenRouter, "luna"),
        (ProviderId::Local, "best"),
    ] {
        let s = format!("{provider}:{name}");
        assert_eq!(parse_model_ref(&s, &none).unwrap(), mref(provider, name));
    }
}

#[test]
fn the_one_m_suffix_is_for_anthropic_models_only() {
    let parse = |s: &str| parse_model_ref(s, &none);
    for s in [
        "astra[1M]",
        "openai:sol[1m]",
        "openai:gpt-6-luna[1m]",
        "gpt-6-luna[1m]",
        "openrouter:openai/gpt-6-luna[1m]",
        "openrouter:anthropic/claude-opus-5-5[1M]",
    ] {
        let err = parse(s).unwrap_err().to_string();
        assert!(err.contains("[1m]"), "{s}: {err}");
        assert!(err.contains("Anthropic models only"), "{s}: {err}");
    }
    // Anthropic's own keep it, whichever way they are named.
    for s in [
        "anthropic:claude-opus-5-5[1m]",
        "opus[1m]",
        "anthropic:opus[1m]",
    ] {
        assert_eq!(
            parse(s).unwrap(),
            mref(ProviderId::Anthropic, "claude-opus-5-5"),
            "{s}"
        );
    }
}

#[test]
fn model_refs_display_as_provider_colon_model() {
    assert_eq!(
        mref(ProviderId::OpenAi, "gpt-6-luna").to_string(),
        "openai:gpt-6-luna"
    );
    assert_eq!(
        mref(ProviderId::OpenRouter, "openai/gpt-6-luna").to_string(),
        "openrouter:openai/gpt-6-luna"
    );
    assert_eq!(
        mref(ProviderId::Anthropic, "claude-opus-5-5").to_string(),
        "anthropic:claude-opus-5-5"
    );
    // What prints, parses back.
    for m in [
        mref(ProviderId::OpenAi, "gpt-6-luna"),
        mref(ProviderId::OpenRouter, "anthropic/claude-opus-5-5"),
        mref(ProviderId::Anthropic, "claude-opus-5-5"),
    ] {
        assert_eq!(parse_model_ref(&m.to_string(), &none).unwrap(), m);
    }
}

#[test]
fn an_alias_is_anthropic_whatever_its_override_names() {
    let env = |v: &str| (v == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "my-opus[1m]".to_owned());
    assert_eq!(
        parse_model_ref("opus", &env).unwrap(),
        mref(ProviderId::Anthropic, "my-opus")
    );
    // An override naming an alias is still the error it was.
    let env = |v: &str| (v == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "haiku".to_owned());
    assert!(
        parse_model_ref("opus", &env)
            .unwrap_err()
            .to_string()
            .contains("ANTHROPIC_DEFAULT_OPUS_MODEL")
    );
}

#[test]
fn provider_names_match_the_log() {
    for p in ProviderId::ALL {
        assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
    }
}

#[test]
fn choose_ref_resolves_once_and_keeps_the_1m_flag() {
    use fusor_provider::models::{Chosen, choose_ref};
    let env = |var: &str| (var == "ANTHROPIC_DEFAULT_OPUS_MODEL").then(|| "my-opus[1m]".to_owned());
    // A provider-prefixed alias resolves through its override, and keeps the override's [1m].
    for s in ["anthropic:opus", "opus", "anthropic:my-opus[1m]"] {
        assert_eq!(
            choose_ref(s, &env).unwrap(),
            Chosen::Model {
                model: mref(ProviderId::Anthropic, "my-opus"),
                one_m: true
            },
            "{s}"
        );
    }
    assert_eq!(
        choose_ref("openai:gpt-6-luna", &none).unwrap(),
        Chosen::Model {
            model: mref(ProviderId::OpenAi, "gpt-6-luna"),
            one_m: false
        }
    );
    assert_eq!(choose_ref("default", &none).unwrap(), Chosen::Default);
    assert_eq!(choose_ref("opusplan", &none).unwrap(), Chosen::OpusPlan);
    assert!(choose_ref("openai:gpt-6-luna[1m]", &none).is_err());
}
