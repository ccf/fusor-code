//! The ChatGPT issuer and discovery of its endpoints.

use std::fmt;
use std::time::Duration;

use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::Value;
use tokio::sync::OnceCell;
use url::{Url, form_urlencoded};

use super::store;

pub(crate) const USER_AGENT: &str = concat!("fusor-code/", env!("CARGO_PKG_VERSION"));
const MAX_BODY: usize = 64 * 1024;

pub(crate) struct Issuer {
    scheme: &'static str,
    host: String,
    port: u16,
    text: String,
}

impl Issuer {
    pub(crate) fn openai() -> Self {
        Issuer {
            scheme: "https",
            host: "auth.openai.com".to_owned(),
            port: 443,
            text: store::ISSUER.to_owned(),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn owns(&self, url: &Url) -> bool {
        url.scheme() == self.scheme
            && url.host_str() == Some(self.host.as_str())
            && url.port_or_known_default() == Some(self.port)
            && url.username().is_empty()
            && url.password().is_none()
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum HttpError {
    Timeout,
    Connect,
    Redirect,
    Status(u16),
    TooLarge,
    NotJson,
    Other,
}

impl HttpError {
    // Discard the original error immediately. It can include a request URL.
    fn classify(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Other
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("the sign-in request timed out"),
            Self::Connect => f.write_str("could not connect to the sign-in server"),
            Self::Redirect => f.write_str("the sign-in server returned a redirect"),
            Self::Status(status) => write!(f, "the sign-in server returned HTTP {status}"),
            Self::TooLarge => f.write_str("the sign-in response is too large"),
            Self::NotJson => f.write_str("the sign-in response is not JSON"),
            Self::Other => f.write_str("the sign-in request failed"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum DiscoveryError {
    Http(HttpError),
    Malformed,
    WrongIssuer,
    ForeignEndpoint { name: &'static str },
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => error.fmt(f),
            Self::Malformed => f.write_str("the sign-in discovery document is malformed"),
            Self::WrongIssuer => f.write_str("the sign-in discovery document names another issuer"),
            Self::ForeignEndpoint { name } => write!(f, "the issuer does not own {name}"),
        }
    }
}

pub(crate) struct Endpoints {
    authorization: Url,
    token: Url,
    jwks: Url,
    revocation: Url,
}

impl Endpoints {
    pub(crate) fn authorization(&self) -> &Url {
        &self.authorization
    }

    pub(crate) fn token(&self) -> &Url {
        &self.token
    }

    pub(crate) fn jwks(&self) -> &Url {
        &self.jwks
    }

    pub(crate) fn revocation(&self) -> &Url {
        &self.revocation
    }
}

pub(crate) struct IssuerClient {
    issuer: Issuer,
    http: Client,
    endpoints: OnceCell<Endpoints>,
}

impl IssuerClient {
    pub(crate) fn new(issuer: Issuer) -> Result<Self, HttpError> {
        let http = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .user_agent(USER_AGENT)
            .https_only(issuer.scheme == "https")
            .build()
            .map_err(HttpError::classify)?;
        Ok(IssuerClient {
            issuer,
            http,
            endpoints: OnceCell::new(),
        })
    }

    pub(crate) fn issuer(&self) -> &Issuer {
        &self.issuer
    }

    pub(crate) async fn discover(&self) -> Result<&Endpoints, DiscoveryError> {
        self.endpoints
            .get_or_try_init(|| async {
                let issuer = self.issuer.as_str();
                let url = Url::parse(&format!("{issuer}/.well-known/openid-configuration"))
                    .map_err(|_| DiscoveryError::Malformed)?;
                let document = self.get_json(&url).await.map_err(DiscoveryError::Http)?;
                let field = |name: &str| {
                    document
                        .get(name)
                        .and_then(Value::as_str)
                        .ok_or(DiscoveryError::Malformed)
                };
                if field("issuer")? != issuer {
                    return Err(DiscoveryError::WrongIssuer);
                }
                let endpoint = |name: &'static str| {
                    let url = Url::parse(field(name)?).map_err(|_| DiscoveryError::Malformed)?;
                    if !self.issuer.owns(&url) {
                        return Err(DiscoveryError::ForeignEndpoint { name });
                    }
                    Ok(url)
                };
                Ok(Endpoints {
                    authorization: endpoint("authorization_endpoint")?,
                    token: endpoint("token_endpoint")?,
                    jwks: endpoint("jwks_uri")?,
                    revocation: endpoint("revocation_endpoint")?,
                })
            })
            .await
    }

    pub(super) async fn get_json(&self, url: &Url) -> Result<Value, HttpError> {
        if !self.issuer.owns(url) {
            return Err(HttpError::Other);
        }
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(HttpError::classify)?;
        let status = response.status();
        if status.is_redirection() {
            return Err(HttpError::Redirect);
        }
        if status != StatusCode::OK {
            return Err(HttpError::Status(status.as_u16()));
        }
        let bytes = read_body(response).await?;
        serde_json::from_slice(&bytes).map_err(|_| HttpError::NotJson)
    }

    pub(super) async fn post_form(
        &self,
        url: &Url,
        pairs: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>), HttpError> {
        let response = self.send_form(url, pairs).await?;
        Ok((response.status().as_u16(), read_body(response).await?))
    }

    // For revocation, which depends only on the status: a large or stalled
    // body must not hide it. The body is never read.
    pub(super) async fn post_form_status(
        &self,
        url: &Url,
        pairs: &[(&str, &str)],
    ) -> Result<u16, HttpError> {
        Ok(self.send_form(url, pairs).await?.status().as_u16())
    }

    async fn send_form(
        &self,
        url: &Url,
        pairs: &[(&str, &str)],
    ) -> Result<reqwest::Response, HttpError> {
        if !self.issuer.owns(url) {
            return Err(HttpError::Other);
        }
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let response = self
            .http
            .post(url.clone())
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body)
            .send()
            .await
            .map_err(HttpError::classify)?;
        if response.status().is_redirection() {
            return Err(HttpError::Redirect);
        }
        Ok(response)
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, HttpError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(HttpError::classify)? {
        if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(HttpError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use url::Url;
    use wiremock::{MockServer, ResponseTemplate};

    use super::{DiscoveryError, HttpError, Issuer};
    use crate::chatgpt::{fake::FakeIssuer, store};

    impl super::IssuerClient {
        pub(crate) fn with_timeout(issuer: Issuer, timeout: std::time::Duration) -> Self {
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(timeout)
                .user_agent(super::USER_AGENT)
                .https_only(issuer.scheme == "https")
                .build()
                .unwrap();
            Self {
                issuer,
                http,
                endpoints: Default::default(),
            }
        }
    }

    impl Issuer {
        pub(crate) fn fake(uri: &str) -> Self {
            let port: u16 = uri
                .strip_prefix("http://127.0.0.1:")
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(uri, format!("http://127.0.0.1:{port}"));
            Issuer {
                scheme: "http",
                host: "127.0.0.1".to_owned(),
                port,
                text: uri.to_owned(),
            }
        }
    }

    #[test]
    fn the_real_issuer_owns_only_https_urls_on_its_own_host() {
        let issuer = Issuer::openai();
        assert_eq!(issuer.as_str(), store::ISSUER);
        assert_eq!(
            format!("{}://{}", issuer.scheme, issuer.host),
            store::ISSUER
        );
        assert_eq!(issuer.port, 443);
        for url in [
            "https://auth.openai.com/api/accounts/authorize",
            "https://auth.openai.com/api/accounts/oauth/token",
            "https://auth.openai.com/.well-known/jwks.json",
            "https://auth.openai.com:443/api/accounts/oauth/token",
        ] {
            assert!(issuer.owns(&Url::parse(url).unwrap()));
        }
        for url in [
            "http://auth.openai.com/x",
            // The right host and port under the wrong scheme: only the scheme check refuses it.
            "http://auth.openai.com:443/x",
            "https://auth.openai.com:8443/x",
            "https://auth.openai.com.example.test/x",
            "https://example.test/x",
            "https://user@auth.openai.com/x",
            "https://user:word@auth.openai.com/x",
            "https://:word@auth.openai.com/x",
            "https://127.0.0.1/x",
            "http://127.0.0.1:1455/x",
        ] {
            assert!(!issuer.owns(&Url::parse(url).unwrap()));
        }
    }

    #[tokio::test]
    async fn discovery_reads_the_four_endpoints_once() {
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let expected = fake.discovery();
        for _ in 0..2 {
            let endpoints = client.discover().await.unwrap();
            for (url, name) in [
                (endpoints.authorization(), "authorization_endpoint"),
                (endpoints.token(), "token_endpoint"),
                (endpoints.jwks(), "jwks_uri"),
                (endpoints.revocation(), "revocation_endpoint"),
            ] {
                assert_eq!(url.as_str(), expected[name].as_str().unwrap());
            }
        }
        assert_eq!(
            fake.requests_to("/.well-known/openid-configuration").await,
            1
        );
    }

    #[tokio::test]
    async fn an_endpoint_off_the_issuers_host_stops_discovery() {
        let other = MockServer::start().await;
        let foreign = format!("{}/other?query=fake-value", other.uri());
        for key in [
            "authorization_endpoint",
            "token_endpoint",
            "jwks_uri",
            "revocation_endpoint",
        ] {
            let fake = FakeIssuer::start().await;
            let mut document = fake.discovery();
            document[key] = json!(foreign);
            fake.with_discovery(document).await;
            let client = fake.client();
            let error = client.discover().await.err().unwrap();
            assert!(matches!(error, DiscoveryError::ForeignEndpoint { name } if name == key));
            assert!(error.to_string().contains(key));
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains("://"));
                assert!(!text.contains("fake-value"));
            }
            assert!(
                client
                    .get_json(&Url::parse(&foreign).unwrap())
                    .await
                    .is_err()
            );
            assert!(other.received_requests().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn a_discovery_document_for_another_issuer_is_refused() {
        for wrong_host in [true, false] {
            let fake = FakeIssuer::start().await;
            let mut document = fake.discovery();
            document["issuer"] = if wrong_host {
                json!("https://example.test")
            } else {
                json!(format!("{}/", fake.uri()))
            };
            fake.with_discovery(document).await;
            assert!(matches!(
                fake.client().discover().await,
                Err(DiscoveryError::WrongIssuer)
            ));
        }
    }

    #[tokio::test]
    async fn discovery_follows_no_redirect_and_caps_the_body() {
        let other = MockServer::start().await;
        for (response, expected) in [
            (
                ResponseTemplate::new(302).insert_header("location", other.uri()),
                HttpError::Redirect,
            ),
            (ResponseTemplate::new(304), HttpError::Redirect),
            (
                ResponseTemplate::new(200)
                    .insert_header("transfer-encoding", "chunked")
                    .set_body_bytes(vec![b' '; 70 * 1024]),
                HttpError::TooLarge,
            ),
            (ResponseTemplate::new(500), HttpError::Status(500)),
            (
                ResponseTemplate::new(200).set_body_string("not JSON"),
                HttpError::NotJson,
            ),
        ] {
            let fake = FakeIssuer::start().await;
            fake.with_discovery_response(response).await;
            let error = fake.client().discover().await.err().unwrap();
            assert_eq!(error, DiscoveryError::Http(expected));
            assert_eq!(
                fake.requests_to("/.well-known/openid-configuration").await,
                1
            );
            assert!(other.received_requests().await.unwrap().is_empty());
        }
    }
}
