//! A loopback issuer for ChatGPT sign-in tests.

use ring::{rand::SystemRandom, rsa, signature::RSA_PKCS1_SHA256};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::issuer::{Issuer, IssuerClient};
use super::random;

pub(crate) struct FakeIssuer {
    server: MockServer,
    key: rsa::KeyPair,
}

impl FakeIssuer {
    pub(crate) async fn start() -> Self {
        let fake = Self {
            server: MockServer::start().await,
            key: rsa::KeyPair::from_pkcs8(include_bytes!("testdata/fake-issuer-rsa.der")).unwrap(),
        };
        let response = ResponseTemplate::new(200).set_body_json(fake.discovery());
        discovery_mock(response)
            .with_priority(2)
            .mount(&fake.server)
            .await;
        key_set_mock(ResponseTemplate::new(200).set_body_json(fake.key_set()))
            .with_priority(2)
            .mount(&fake.server)
            .await;
        fake
    }

    pub(crate) fn key_set(&self) -> Value {
        let public = rsa::PublicKeyComponents::<Vec<u8>>::from(self.key.public());
        json!({"keys": [{
            "kty": "RSA", "kid": "fake-key", "alg": "RS256", "use": "sig",
            "n": random::encode(&public.n), "e": random::encode(&public.e),
        }]})
    }

    pub(crate) async fn with_key_set_response(&self, response: ResponseTemplate) {
        key_set_mock(response)
            .with_priority(1)
            .mount(&self.server)
            .await;
    }

    pub(crate) fn id_token(&self, claims: Value) -> String {
        self.id_token_with(json!({"alg":"RS256", "kid":"fake-key"}), claims)
    }

    pub(crate) fn id_token_with(&self, header: Value, claims: Value) -> String {
        let header = random::encode(header.to_string().as_bytes());
        let payload = random::encode(claims.to_string().as_bytes());
        let message = format!("{header}.{payload}");
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message.as_bytes(),
                &mut signature,
            )
            .unwrap();
        format!("{message}.{}", random::encode(&signature))
    }

    pub(crate) fn issuer(&self) -> Issuer {
        Issuer::fake(&self.uri())
    }

    pub(crate) fn client(&self) -> IssuerClient {
        IssuerClient::new(self.issuer()).unwrap()
    }

    pub(crate) fn uri(&self) -> String {
        self.server.uri()
    }

    pub(crate) async fn requests_to(&self, path: &str) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == path)
            .count()
    }

    pub(crate) fn discovery(&self) -> Value {
        let uri = self.uri();
        json!({
            "issuer": uri,
            "authorization_endpoint": format!("{uri}/api/accounts/authorize"),
            "token_endpoint": format!("{uri}/api/accounts/oauth/token"),
            "jwks_uri": format!("{uri}/.well-known/jwks.json"),
            "revocation_endpoint": format!("{uri}/oauth/revoke"),
        })
    }

    pub(crate) async fn with_discovery(&self, value: Value) {
        self.with_discovery_response(ResponseTemplate::new(200).set_body_json(value))
            .await;
    }

    pub(crate) async fn with_discovery_response(&self, response: ResponseTemplate) {
        discovery_mock(response)
            .with_priority(1)
            .mount(&self.server)
            .await;
    }
}

fn discovery_mock(response: ResponseTemplate) -> Mock {
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration"))
        .respond_with(response)
}

fn key_set_mock(response: ResponseTemplate) -> Mock {
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(response)
}
