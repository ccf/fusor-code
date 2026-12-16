//! A loopback issuer for ChatGPT sign-in tests.

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::issuer::{Issuer, IssuerClient};

pub(crate) struct FakeIssuer {
    server: MockServer,
}

impl FakeIssuer {
    pub(crate) async fn start() -> Self {
        let fake = Self {
            server: MockServer::start().await,
        };
        let response = ResponseTemplate::new(200).set_body_json(fake.discovery());
        discovery_mock(response)
            .with_priority(2)
            .mount(&fake.server)
            .await;
        fake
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
