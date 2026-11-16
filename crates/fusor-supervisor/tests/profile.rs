//! The built-in pairing profiles and their Standard and Max levels (Ruling P14).

use fusor_protocol::{Effort, ModelRef, ProviderId};
use fusor_supervisor::Limits;
use fusor_supervisor::profile::{self, LevelName, Profile};

fn at(provider: ProviderId, model: &str) -> ModelRef {
    ModelRef {
        provider,
        model: model.to_owned(),
    }
}

/// An effort's rank, lowest first.
fn rank(e: Effort) -> usize {
    [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::XHigh,
        Effort::Max,
    ]
    .iter()
    .position(|x| *x == e)
    .unwrap()
}

#[test]
fn builtin_profiles_load() {
    let names: Vec<&str> = profile::builtins()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["opus-luna", "opus-luna-openrouter", "opus-haiku", "generic"]
    );
    for p in profile::builtins() {
        assert_eq!(p.version, 1, "{}", p.name);
    }
    // Each shipped pairing gets its own profile.
    let opus = at(ProviderId::Anthropic, "claude-opus-5-5");
    let luna = at(ProviderId::OpenAi, "gpt-6-luna");
    let haiku = at(ProviderId::Anthropic, "claude-haiku-5-5");
    let or_opus = at(ProviderId::OpenRouter, "anthropic/claude-opus-5.5");
    let or_luna = at(ProviderId::OpenRouter, "openai/gpt-6-luna");
    assert_eq!(profile::for_pairing(&opus, &luna).name, "opus-luna");
    assert_eq!(
        profile::for_pairing(&or_opus, &or_luna).name,
        "opus-luna-openrouter"
    );
    assert_eq!(profile::for_pairing(&opus, &haiku).name, "opus-haiku");
    assert_eq!(
        profile::for_pairing(&opus, &luna).label(LevelName::Max),
        "opus-luna@1/max"
    );
}

#[test]
fn profile_with_unknown_key_is_refused() {
    let good = r#"{
        "name": "t", "version": 1,
        "lead": "anthropic:claude-opus-5-5", "sidekick": "openai:gpt-6-luna",
        "levels": {
            "standard": {"lead_effort": "medium", "sidekick_effort": "medium",
                         "limits": {}, "routing": {}},
            "max": {"lead_effort": "high", "sidekick_effort": "high",
                    "limits": {"max_attempts": 3}, "routing": {}}
        }
    }"#;
    let p = Profile::parse(good).unwrap();
    assert_eq!(p.lead, Some(at(ProviderId::Anthropic, "claude-opus-5-5")));
    assert_eq!(p.levels.max.limits.max_attempts, Some(3));
    // An unknown key at any depth is refused, never ignored.
    for (from, to) in [
        (r#""version": 1,"#, r#""version": 1, "prompt": "x","#),
        (r#""limits": {},"#, r#""limits": {}, "extra": 1,"#),
        (
            r#""limits": {"max_attempts": 3}"#,
            r#""limits": {"max_attempts": 3, "denials_total": 9}"#,
        ),
        (r#""routing": {}}"#, r#""routing": {"keep": []}}"#),
        (r#""levels": {"#, r#""levels": {"ultra": {},"#),
    ] {
        let bad = good.replacen(from, to, 1);
        assert_ne!(bad, good, "{from}");
        let e = Profile::parse(&bad).unwrap_err();
        assert!(e.to_string().contains("unknown"), "{from}: {e}");
    }
    // A model without its provider is refused.
    let bare = good.replace("anthropic:claude-opus-5-5", "claude-opus-5-5");
    assert!(Profile::parse(&bare).is_err());
}

#[test]
fn unknown_pairing_gets_generic_profile() {
    let p = profile::for_pairing(
        &at(ProviderId::Anthropic, "claude-sonnet-5"),
        &at(ProviderId::OpenAi, "gpt-6-luna"),
    );
    assert_eq!(p.name, "generic");
    // Opus with Luna through mixed routes is not a shipped pairing either.
    let p = profile::for_pairing(
        &at(ProviderId::Anthropic, "claude-opus-5-5"),
        &at(ProviderId::OpenRouter, "openai/gpt-6-luna"),
    );
    assert_eq!(p.name, "generic");
}

#[test]
fn max_level_raises_efforts_and_limits() {
    for p in profile::builtins() {
        let (std, max) = (p.level(LevelName::Standard), p.level(LevelName::Max));
        // Standard delegates freely with medium sidekick effort, on the default limits.
        assert_eq!(std.sidekick_effort, Effort::Medium, "{}", p.name);
        assert_eq!(std.limits.apply(Limits::default()), Limits::default());
        assert!(rank(max.lead_effort) > rank(std.lead_effort), "{}", p.name);
        assert!(
            rank(max.sidekick_effort) > rank(std.sidekick_effort),
            "{}",
            p.name
        );
        let (base, raised) = (Limits::default(), max.limits.apply(Limits::default()));
        assert!(raised.max_attempts > base.max_attempts, "{}", p.name);
        assert!(raised.lead_decisions > base.lead_decisions, "{}", p.name);
        // Only the four overridable limits move.
        assert_eq!(
            Limits {
                max_attempts: base.max_attempts,
                lead_decisions: base.lead_decisions,
                step_budget_max_cents: base.step_budget_max_cents,
                step_budget_max_s: base.step_budget_max_s,
                ..raised.clone()
            },
            base
        );
    }
    // Overrides apply over the limits given, not over the defaults.
    let tweaked = Limits {
        min_free_bytes: 1,
        ..Limits::default()
    };
    let p = profile::builtins().first().unwrap();
    assert_eq!(
        p.level(LevelName::Max)
            .limits
            .apply(tweaked.clone())
            .min_free_bytes,
        1
    );
    assert_eq!("max".parse::<LevelName>().unwrap(), LevelName::Max);
    assert!("ultra".parse::<LevelName>().is_err());
}
