//! Exercise client preparation directly. An active critic still stops launch.

use super::*;
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};

fn model(name: &str) -> ModelRef {
    fusor_provider::models::parse_model_ref(name, &|_| None).unwrap()
}

#[tokio::test]
async fn a_third_provider_uses_its_own_key_and_the_shared_scanner() {
    let f = Fixture::new();
    let mut process = f.process();
    process
        .env
        .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
    process.env.insert(
        "OPENROUTER_API_KEY".into(),
        "fake-router-key-for-clients".into(),
    );
    let server = MockServer::start().await;
    let dir = &process.paths.fusor_dir;
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("settings.json"),
        json!({"providers":{
            "anthropic":{"baseUrl":server.uri()},
            "openai":{"baseUrl":server.uri()},
            "openrouter":{"baseUrl":server.uri()}
        }})
        .to_string(),
    )
    .unwrap();
    let (settings, _) = load_settings(&process.paths, &process.fs, TrustState::Trusted, None);
    for id in [Anthropic, OpenRouter, OpenAi] {
        assert_eq!(
            settings.base_url(id.as_str()).unwrap().as_str(),
            format!("{}/", server.uri())
        );
    }
    let (keys, scanner) = keys_and_scanner(&process);
    let selection = scripted(Snapshot::missing(), true, &[]);
    let lead = model("opus");
    let side = model("openrouter:openai/gpt-6-luna");
    let critic = model("astra");
    let used = checked_providers(&selection, &lead, Some(&side), Some(&critic)).unwrap();
    assert_eq!(used, [Anthropic, OpenRouter, OpenAi]);
    let providers = prepare_clients(
        &selection,
        Providers::new(),
        used,
        &keys,
        &settings,
        &scanner,
    )
    .unwrap();
    let client = providers.get(OpenAi).unwrap();
    // A token learned after construction must still block a switch probe.
    // Only the local model-list GET below reaches the fixture.
    scanner.learn("DEPLOY_TOKEN", DEPLOY);
    for provider in [Anthropic, OpenRouter, OpenAi] {
        let probe = switch_request("scan-only", DEPLOY);
        let blocked = providers
            .get(provider)
            .unwrap()
            .stream(&probe)
            .await
            .err()
            .unwrap();
        assert_eq!(blocked.class, ErrorClass::Invalid);
        assert!(blocked.message.contains("DEPLOY_TOKEN"));
    }
    assert_eq!(client.check().await.unwrap_err().status, Some(404));
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].url.path(), "/v1/models");
    assert_eq!(
        received[0].headers["authorization"],
        format!("Bearer {SWITCH_KEY}")
    );
}

#[test]
fn a_critic_can_be_the_only_plan_role_or_share_the_checked_sidekick_client() {
    let f = Fixture::new();
    let mut process = f.process();
    process
        .env
        .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
    let (settings, _) = load_settings(&process.paths, &process.fs, TrustState::Trusted, None);
    // Deliberately retain the spare key here, even though split_keys strips
    // it in production. A cache miss must still stop client preparation.
    let (keys, scanner) = keys_and_scanner(&process);
    assert!(keys.get(OpenAi).is_some());
    let selection = scripted(signed_in(), true, &["gpt-6.3-astra"]);
    let lead = model("opus");
    let critic = model("astra");
    let plan: Arc<dyn Provider> = Arc::new(FakeProvider::default().with_id(OpenAi).on_plan());
    let clients = Providers::new().with(fake_lead(0));
    for side in [None, Some(&critic)] {
        let used = checked_providers(&selection, &lead, side, Some(&critic)).unwrap();
        assert_eq!(used, [Anthropic, OpenAi]);
        let build =
            |cache| prepare_clients(&selection, cache, used.clone(), &keys, &settings, &scanner);
        assert_eq!(build(clients.clone()).unwrap_err(), UNAVAILABLE);
        let key = fake_lead_at(OpenAi, 0);
        assert_eq!(build(clients.clone().with(key)).unwrap_err(), UNAVAILABLE);
        let ready = build(clients.clone().with(plan.clone())).unwrap();
        assert!(Arc::ptr_eq(&plan, &ready.get(critic.provider).unwrap()));
        if let Some(side) = side {
            assert!(Arc::ptr_eq(
                &ready.get(side.provider).unwrap(),
                &ready.get(critic.provider).unwrap()
            ));
        }
        let unlisted = model("sol");
        assert_eq!(
            checked_providers(&selection, &lead, side, Some(&unlisted)).unwrap_err(),
            selection.check_role("critic", &unlisted).unwrap_err()
        );
    }
}
