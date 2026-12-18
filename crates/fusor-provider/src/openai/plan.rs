//! ChatGPT plan access. Only this module turns a plan token into a header.

use std::sync::Arc;

use async_trait::async_trait;
use fusor_protocol::ErrorClass;
use futures::stream::BoxStream;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, Request, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use super::request::{self, Wire};
use super::{provider_error, sse};
use crate::anthropic::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT};
use crate::errors::classify_openai_plan;
use crate::provider::{
    ModelRequest, ProviderError, StreamEvent, join, model_ids, observe, wire_bytes,
};

/// Why the source has no token to give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStop {
    /// The sign-in cannot be used. Pause the session.
    SignInEnded,
    /// No token for now. Retry as a dropped request.
    Unavailable,
}

/// Supplies opaque access tokens. The source owns expiry and refresh.
#[async_trait]
pub trait PlanTokenSource: Send + Sync {
    /// The token for the next request. Called before every request.
    ///
    /// It may be called again straight after a failed `replace`, by a retry or by
    /// another session. An implementation should remember the token it was told was
    /// rejected and not hand it out again while it has nothing better.
    async fn current(&self) -> Result<SecretString, PlanStop>;
    /// A token to replace one the API just answered with a 401.
    ///
    /// Several sessions may call this with the same rejected token.
    async fn replace(&self, rejected: &SecretString) -> Result<SecretString, PlanStop>;
}

// OpenAI's pages for the sign-in programme, read 2026-12-15.
const PLAN_ORIGIN: &str = "https://api.openai.com";
const FAILED: &str = "ChatGPT plan request failed";
const ENDED: &str = "ChatGPT sign-in ended";
const UNAVAILABLE: &str = "could not refresh the ChatGPT sign-in";
const TRANSPORT: &str = "the request to OpenAI failed";
const REDIRECT: &str = "OpenAI answered with a redirect";
const EXPECTED_STREAM: &str = "expected an event stream";
const INVALID_LIST: &str = "the model list is not JSON";
pub(super) const CUT_STREAM: &str = "the stream from OpenAI was cut";
pub(super) const INVALID_EVENT: &str = "OpenAI sent a stream event that could not be read";

pub(super) fn plan_message(code: Option<&str>) -> String {
    match code {
        Some(code) => format!("{FAILED}: {code}"),
        None => FAILED.to_owned(),
    }
}

fn ended_message(code: Option<&str>) -> String {
    match code {
        None | Some("unknown") => ENDED.to_owned(),
        Some(code) => format!("{ENDED}: {code}"),
    }
}

fn stopped(stop: PlanStop) -> ProviderError {
    match stop {
        PlanStop::SignInEnded => provider_error(ErrorClass::SignInEnded, None, ENDED.into()),
        PlanStop::Unavailable => provider_error(ErrorClass::Dropped, None, UNAVAILABLE.into()),
    }
}

fn transport(_: reqwest::Error) -> ProviderError {
    provider_error(ErrorClass::Dropped, None, TRANSPORT.into())
}

async fn failure(resp: Response) -> ProviderError {
    let status = Some(resp.status().as_u16());
    if resp.status().is_redirection() {
        return provider_error(ErrorClass::Dropped, status, REDIRECT.into());
    }
    let headers = resp.headers().clone();
    let text = resp.text().await.unwrap_or_default();
    observe!(http_error(&text));
    let failure = classify_openai_plan(status, &headers, &text);
    let message = if status == Some(401) {
        ended_message(failure.code.as_deref())
    } else {
        plan_message(failure.code.as_deref())
    };
    provider_error(failure.class, status, message)
}

struct PlanOrigin {
    base: Url,
}

impl PlanOrigin {
    fn openai() -> Self {
        PlanOrigin {
            base: Url::parse(PLAN_ORIGIN).expect("fixed OpenAI origin"),
        }
    }

    fn url(&self, segments: &[&str]) -> Url {
        join(&self.base, segments).expect("an HTTP origin takes a path")
    }

    fn owns(&self, url: &Url) -> bool {
        url.scheme() == self.base.scheme()
            && url.host() == self.base.host()
            && url.port_or_known_default() == self.base.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none()
    }
}

pub(super) struct PlanAccess {
    origin: PlanOrigin,
    source: Arc<dyn PlanTokenSource>,
    client: reqwest::Client,
}

impl PlanAccess {
    pub(super) fn new(source: Arc<dyn PlanTokenSource>) -> Self {
        Self::with_origin(PlanOrigin::openai(), source)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn at_loopback(base: Url, source: Arc<dyn PlanTokenSource>) -> Self {
        assert!(
            base.scheme() == "http"
                && base.host_str() == Some("127.0.0.1")
                && base.port().is_some()
                && base.path() == "/"
                && base.query().is_none()
                && base.fragment().is_none()
                && base.username().is_empty()
                && base.password().is_none(),
            "plan tests require an HTTP loopback origin with an explicit port"
        );
        Self::with_origin(PlanOrigin { base }, source)
    }

    fn with_origin(origin: PlanOrigin, source: Arc<dyn PlanTokenSource>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .read_timeout(DEFAULT_READ_TIMEOUT)
            .redirect(Policy::none())
            .https_only(origin.base.scheme() == "https")
            .build()
            .expect("the HTTP client's TLS backend initialises");
        Self {
            origin,
            source,
            client,
        }
    }

    fn bearer(&self, url: &Url, token: &SecretString) -> Result<HeaderValue, ProviderError> {
        if !self.origin.owns(url) {
            return Err(provider_error(
                ErrorClass::Invalid,
                None,
                "invalid ChatGPT plan destination".into(),
            ));
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
            .map_err(|_| provider_error(ErrorClass::SignInEnded, None, ENDED.into()))?;
        value.set_sensitive(true);
        Ok(value)
    }

    async fn attempt(
        &self,
        mut request: Request,
        token: &SecretString,
    ) -> Result<Response, ProviderError> {
        let auth = self.bearer(request.url(), token)?;
        observe!(request(&request));
        request.headers_mut().insert(AUTHORIZATION, auth);
        let response = self.client.execute(request).await;
        observe!(response(&response));
        response.map_err(transport)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<Vec<u8>>,
    ) -> Result<Response, ProviderError> {
        let mut builder = self.client.request(method, url);
        if let Some(body) = body {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "text/event-stream")
                .body(body);
        }
        let request = builder.build().map_err(transport)?;
        // Keep an unsigned copy. Both attempts share the same buffered body.
        let first = request
            .try_clone()
            .expect("plan request bodies are buffered");
        let token = self.source.current().await.map_err(stopped)?;
        let resp = self.attempt(first, &token).await?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            return Ok(resp);
        }
        drop(resp);
        let replacement = self.source.replace(&token).await.map_err(stopped)?;
        let resp = self.attempt(request, &replacement).await?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(failure(resp).await);
        }
        Ok(resp)
    }

    pub(super) async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let (body, cache) = request::build(req, Wire::Plan);
        let url = self.origin.url(&["v1", "responses"]);
        let resp = self.send(Method::POST, url, Some(wire_bytes(body))).await?;
        if !resp.status().is_success() {
            return Err(failure(resp).await);
        }
        let is_stream = match resp.headers().get(CONTENT_TYPE) {
            // A plan stream can arrive without a Content-Type header.
            None => resp.status() == StatusCode::OK,
            Some(value) => value.to_str().is_ok_and(|content_type| {
                let essence = content_type.split(';').next().unwrap_or("").trim();
                essence.eq_ignore_ascii_case("text/event-stream")
            }),
        };
        if !is_stream {
            let error = provider_error(
                ErrorClass::Invalid,
                Some(resp.status().as_u16()),
                EXPECTED_STREAM.into(),
            );
            observe!(non_stream(resp).await);
            return Err(error);
        }
        Ok(sse::events(resp.bytes_stream(), cache, Wire::Plan))
    }

    pub(super) async fn models(&self) -> Result<Vec<String>, ProviderError> {
        let url = self.origin.url(&["v1", "models"]);
        let resp = self.send(Method::GET, url, None).await?;
        if !resp.status().is_success() {
            return Err(failure(resp).await);
        }
        let status = Some(resp.status().as_u16());
        let body = resp.bytes().await.map_err(transport)?;
        let list = serde_json::from_slice(&body)
            .map_err(|_| provider_error(ErrorClass::Invalid, status, INVALID_LIST.into()))?;
        Ok(model_ids(&list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai::OpenAiProvider;

    const TOKEN: &str = "fake-plan-token-1";

    struct Source(SecretString);

    #[async_trait]
    impl PlanTokenSource for Source {
        async fn current(&self) -> Result<SecretString, PlanStop> {
            Ok(self.0.clone())
        }

        async fn replace(&self, _: &SecretString) -> Result<SecretString, PlanStop> {
            Err(PlanStop::SignInEnded)
        }
    }

    fn source() -> Arc<dyn PlanTokenSource> {
        Arc::new(Source(TOKEN.into()))
    }

    #[test]
    fn the_plan_token_goes_only_to_api_openai_com() {
        let plan = PlanAccess::new(source());
        let origin = PlanOrigin::openai();
        for path in ["responses", "models"] {
            let url = origin.url(&["v1", path]);
            assert_eq!(url.as_str(), format!("https://api.openai.com/v1/{path}"));
            assert!(origin.owns(&url));
            assert!(plan.bearer(&url, &TOKEN.into()).unwrap().is_sensitive());
            let invalid = plan
                .bearer(&url, &"fake-plan-token-1\n".into())
                .unwrap_err();
            assert_eq!(invalid.class, ErrorClass::SignInEnded);
            assert!(!format!("{invalid:?}").contains(TOKEN));
        }
        assert!(origin.owns(&Url::parse("https://api.openai.com:443/v1/models").unwrap()));
        for foreign in [
            "http://api.openai.com/v1/responses",
            "http://api.openai.com:443/x",
            "https://api.openai.com:8443/x",
            "https://api.openai.com.example.test/x",
            "https://example.test/x",
            "https://user@api.openai.com/x",
            "https://:pass@api.openai.com/x",
            "https://chatgpt.com/backend-api/x",
            "http://127.0.0.1:1455/x",
        ] {
            let url = Url::parse(foreign).unwrap();
            assert!(!origin.owns(&url));
            let err = plan.bearer(&url, &TOKEN.into()).unwrap_err();
            assert_eq!(err.class, ErrorClass::Invalid);
            assert!(!format!("{err:?}").contains(TOKEN));
        }

        let read = |name| {
            std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("src/openai")
                    .join(name),
            )
            .unwrap()
        };
        let file = read("plan.rs");
        let (code, _) = file.rsplit_once("#[cfg(test)]\nmod tests").unwrap();
        let gate = r#"feature = "test-util""#;
        for (pinned, count) in [
            ("api.openai.com", 1),
            ("expose_secret", 1),
            (gate, 1),
            // The origin's field, the fixed origin and the loopback parameter.
            ("base:", 3),
            // The client's field and its one builder.
            ("Client", 2),
            ("Client::builder", 1),
            ("Policy::none()", 1),
            (".https_only(", 1),
        ] {
            assert_eq!(code.matches(pinned).count(), count, "{pinned}");
        }
        for banned in [
            "tracing::",
            "log::",
            "println!",
            "eprintln!",
            "print!",
            "eprint!",
            "dbg!",
            "{:?}",
            ":?}",
            "backend-api",
            "base_url",
            "env::",
            ".base =",
            "&mut ",
            ".proxy(",
            "danger_",
        ] {
            assert!(!code.contains(banned), "{banned}");
        }
        let mut previous = "";
        let mut constructors = Vec::new();
        let mut function = "";
        let mut public_signature = false;
        for line in code.lines().map(str::trim) {
            if line.starts_with("fn ") || line.contains(" fn ") {
                function = line;
                let loopback = line.starts_with("pub(super) fn at_loopback(");
                if loopback {
                    assert!(previous.contains(gate));
                }
                public_signature = line.starts_with("pub") && !loopback;
            }
            if public_signature {
                assert!(!line.contains("Url"), "{line}");
                public_signature = !line.contains('{');
            }
            if line.contains("PlanOrigin {")
                && !line.starts_with("struct ")
                && !line.starts_with("impl ")
            {
                constructors.push(function);
            }
            previous = line;
        }
        assert_eq!(constructors.len(), 2);
        assert!(constructors[0].starts_with("fn openai()"));
        assert!(constructors[1].starts_with("pub(super) fn at_loopback("));

        let module = read("mod.rs");
        assert!(
            module
                .lines()
                .any(|l| l.trim() == "pub fn plan(source: Arc<dyn PlanTokenSource>) -> Self {")
        );
        assert_eq!(module.matches("plan_at_loopback").count(), 1);
        for line in module.lines() {
            if line.contains("plan_at_loopback") {
                assert!(previous.contains(gate));
            }
            previous = line;
        }
    }

    #[test]
    fn the_loopback_origin_refuses_anything_else() {
        for base in [
            "http://localhost:1",
            "https://127.0.0.1:1",
            "http://127.0.0.1",
            "http://127.0.0.1:1/v1",
            "http://127.0.0.1:1/?query",
            "http://127.0.0.1:1/#fragment",
            "http://user@127.0.0.1:1",
            "http://:pass@127.0.0.1:1",
            "http://api.openai.com",
        ] {
            let url = Url::parse(base).unwrap();
            assert!(std::panic::catch_unwind(|| PlanAccess::at_loopback(url, source())).is_err());
        }
    }

    #[test]
    fn debug_shows_neither_a_key_nor_a_token() {
        let base = Url::parse("https://example.test").unwrap();
        let key = OpenAiProvider::new(base, "fake-key-1".into());
        let plan = OpenAiProvider::plan(source());
        assert_eq!(format!("{plan:?}"), "OpenAiProvider(plan)");
        let debug = format!("{key:?} {plan:?}");
        assert!(debug.contains("example.test"));
        assert!(debug.contains("plan"));
        assert!(!debug.contains("fake-key-1"));
        assert!(!debug.contains(TOKEN));
    }
}
