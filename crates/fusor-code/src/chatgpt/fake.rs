//! A loopback issuer for ChatGPT sign-in tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fusor_protocol::Timestamp;
use ring::{rand::SystemRandom, rsa, signature::RSA_PKCS1_SHA256};
use secrecy::SecretString;
use serde_json::{Value, json};
use time::SignedDuration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::issuer::{Issuer, IssuerClient};
use super::random;

const TOKEN: &str = "/api/accounts/oauth/token";
const REVOCATION: &str = "/oauth/revoke";

pub(crate) struct FakeIssuer {
    server: MockServer,
    key: rsa::KeyPair,
    next_grant: AtomicUsize,
}

impl FakeIssuer {
    pub(crate) async fn start() -> Self {
        let fake = Self {
            server: MockServer::start().await,
            key: rsa::KeyPair::from_pkcs8(include_bytes!("testdata/fake-issuer-rsa.der")).unwrap(),
            next_grant: AtomicUsize::new(1),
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

    pub(crate) fn grant(&self, claims: Value, scope: &str) -> ResponseTemplate {
        self.grant_with(claims, scope, json!({}))
    }

    pub(crate) fn grant_with(&self, claims: Value, scope: &str, extra: Value) -> ResponseTemplate {
        let n = self.next_grant.fetch_add(1, Ordering::Relaxed);
        let mut grant = json!({
            "access_token": format!("fake-access-{n}"),
            "refresh_token": format!("fake-refresh-{n}"),
            "id_token": self.id_token(claims),
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": scope,
        });
        let Value::Object(fields) = extra else {
            panic!("extra grant fields must be an object");
        };
        // A null override omits the field from the reply.
        let body = grant.as_object_mut().unwrap();
        body.extend(fields);
        body.retain(|_, value| !value.is_null());
        ResponseTemplate::new(200).set_body_json(grant)
    }

    async fn post_answer(&self, endpoint: &str, answer: impl Respond + 'static) {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(answer)
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    pub(crate) async fn token_answers(&self, answers: Vec<ResponseTemplate>) {
        for answer in answers {
            self.post_answer(TOKEN, answer).await;
        }
    }

    pub(crate) async fn token_answer_delayed(&self, delay: Duration, answer: ResponseTemplate) {
        self.post_answer(TOKEN, answer.set_delay(delay)).await;
    }

    pub(crate) async fn revocation_held(
        &self,
        token: &str,
        delay: Duration,
    ) -> tokio::sync::mpsc::Receiver<()> {
        let (arrived, receiver) = tokio::sync::mpsc::channel(1);
        let token = token.to_owned();
        Mock::given(method("POST"))
            .and(path(REVOCATION))
            .respond_with(move |request: &Request| {
                let response = ResponseTemplate::new(200);
                if url::form_urlencoded::parse(&request.body)
                    .any(|(k, v)| k == "token" && v == token)
                {
                    let _ = arrived.try_send(());
                    response.set_delay(delay)
                } else {
                    response
                }
            })
            .mount(&self.server)
            .await;
        receiver
    }

    pub(crate) async fn revocation_answers(&self, statuses: Vec<u16>) {
        for status in statuses {
            self.revocation_response(ResponseTemplate::new(status))
                .await;
        }
    }

    pub(crate) async fn revocation_response(&self, answer: ResponseTemplate) {
        self.post_answer(REVOCATION, answer).await;
    }

    pub(crate) async fn token_answer_after(
        &self,
        before: impl Fn() + Send + Sync + 'static,
        answer: ResponseTemplate,
    ) {
        self.post_answer(TOKEN, after(before, answer)).await;
    }

    pub(crate) async fn revocation_answer_after(
        &self,
        before: impl Fn() + Send + Sync + 'static,
        status: u16,
    ) {
        self.post_answer(REVOCATION, after(before, ResponseTemplate::new(status)))
            .await;
    }

    pub(crate) async fn key_set_answer_after(&self, before: impl Fn() + Send + Sync + 'static) {
        let answer = ResponseTemplate::new(200).set_body_json(self.key_set());
        key_set_mock(after(before, answer))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    async fn bodies(&self, endpoint: &str) -> Vec<Vec<(String, String)>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == endpoint)
            .map(|request| {
                assert_eq!(request.method, "POST");
                assert!(request.url.query().is_none());
                assert_eq!(
                    request.headers["content-type"],
                    "application/x-www-form-urlencoded"
                );
                url::form_urlencoded::parse(&request.body)
                    .into_owned()
                    .collect()
            })
            .collect()
    }

    pub(crate) async fn token_bodies(&self) -> Vec<Vec<(String, String)>> {
        self.bodies(TOKEN).await
    }

    pub(crate) async fn revocation_bodies(&self) -> Vec<Vec<(String, String)>> {
        self.bodies(REVOCATION).await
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
            "token_endpoint": format!("{uri}{TOKEN}"),
            "jwks_uri": format!("{uri}/.well-known/jwks.json"),
            "revocation_endpoint": format!("{uri}{REVOCATION}"),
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

fn key_set_mock(response: impl Respond + 'static) -> Mock {
    Mock::given(method("GET"))
        .and(path("/.well-known/jwks.json"))
        .respond_with(response)
}

fn after(before: impl Fn() + Send + Sync + 'static, answer: ResponseTemplate) -> impl Respond {
    move |_: &Request| {
        before();
        answer.clone()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Browser<'a> {
    Approve { client_id: Option<&'a str> },
    Deny(&'a str),
    WrongState,
}

pub(crate) async fn browse(url: &str, answer: Browser<'_>) {
    let url = Url::parse(url).unwrap();
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).unwrap().1;
    let mut redirect = Url::parse(&param("redirect_uri")).unwrap();
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    let port = redirect.port_or_known_default().unwrap();
    let wrong = matches!(answer, Browser::WrongState);
    let state = param("state");
    {
        let mut pairs = redirect.query_pairs_mut();
        pairs.append_pair("state", if wrong { "fake-wrong" } else { &state });
        if let Browser::Deny(error) = answer {
            pairs.append_pair("error", error);
        } else {
            pairs.append_pair("code", "fake-code-1");
            if let Browser::Approve {
                client_id: Some(id),
            } = answer
            {
                pairs.append_pair("client_id", id);
            }
        }
    }
    let target = &redirect[url::Position::BeforePath..];
    let request = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).await.unwrap();
    let expected = if wrong { "400" } else { "200" };
    assert_eq!(status.split_whitespace().nth(1), Some(expected));
}

#[derive(Clone)]
pub(crate) struct TestClock(Arc<Mutex<Timestamp>>);

impl TestClock {
    pub(crate) fn at(text: &str) -> Self {
        Self(Arc::new(Mutex::new(text.parse().unwrap())))
    }

    pub(crate) fn advance(&self, seconds: i64) {
        *self.0.lock().unwrap() += SignedDuration::seconds(seconds);
    }

    pub(crate) fn reader(&self) -> impl Fn() -> Timestamp + Send + Sync + 'static + use<> {
        let clock = self.clone();
        move || *clock.0.lock().unwrap()
    }
}

/// The plan provider's Responses endpoint, separate from the issuer.
pub(crate) struct FakeResponses {
    server: MockServer,
}

impl FakeResponses {
    pub(crate) async fn start() -> Self {
        Self {
            server: MockServer::start().await,
        }
    }

    pub(crate) fn uri(&self) -> String {
        self.server.uri()
    }

    pub(crate) async fn answers(&self, answers: Vec<ResponseTemplate>) {
        for answer in answers {
            Mock::given(method("POST"))
                .and(path("/v1/responses"))
                .respond_with(answer)
                .up_to_n_times(1)
                .mount(&self.server)
                .await;
        }
    }

    pub(crate) async fn models(&self, body: Value) {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    pub(crate) fn completed() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{}}}\n\n",
            "text/event-stream",
        )
    }

    pub(crate) async fn bearer_tokens(&self) -> Vec<SecretString> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                let token = request.headers["authorization"]
                    .to_str()
                    .unwrap()
                    .strip_prefix("Bearer ")
                    .unwrap();
                SecretString::from(token)
            })
            .collect()
    }

    pub(crate) async fn bodies(&self) -> Vec<Vec<u8>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .map(|request| request.body)
            .collect()
    }
}
