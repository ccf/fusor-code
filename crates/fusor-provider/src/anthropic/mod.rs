//! The Anthropic Messages API client.

mod request;
pub(crate) mod sse;

use std::time::Duration;

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, ProviderId};
use futures::stream::BoxStream;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::cache::RequestCache;
use crate::errors::classify_anthropic;
use crate::provider::{ModelRequest, Provider, ProviderError, StreamEvent, join, list_ids};

/// Moved to [`crate::prefix`] (Ruling P3); re-exported here for one release.
pub use crate::prefix::{parse_prefix, prefix_bytes};
pub use request::build_body;
pub use sse::INVALID_JSON_KEY;

/// The API version every request sends.
pub const ANTHROPIC_VERSION: &str = "2026-10-21";

/// How long to wait for a connection.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a single read may stall, while waiting for headers or between stream chunks.
/// Adaptive thinking can be silent for a while, but pings arrive well inside this.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(300);

fn provider_error(class: ErrorClass, status: Option<u16>, message: String) -> ProviderError {
    ProviderError {
        class,
        status,
        message: message.into(),
        usage: None,
    }
}

/// Streams Messages API responses. `Debug` never shows the key.
#[derive(Debug)]
pub struct AnthropicProvider {
    base_url: Url,
    api_key: SecretString,
    client: reqwest::Client,
}

impl AnthropicProvider {
    /// A client for the API at `base_url`, such as `https://api.anthropic.com`.
    pub fn new(base_url: Url, api_key: SecretString) -> Self {
        Self::with_timeouts(
            base_url,
            api_key,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_READ_TIMEOUT,
        )
    }

    /// As [`AnthropicProvider::new`], with the connect and per-read timeouts given. A
    /// timeout surfaces as a `Dropped` error.
    pub fn with_timeouts(
        base_url: Url,
        api_key: SecretString,
        connect: Duration,
        read: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(connect)
            .read_timeout(read)
            .build()
            .expect("the HTTP client's TLS backend initialises");
        Self {
            base_url,
            api_key,
            client,
        }
    }

    /// `{base_url}/v1/messages`, keeping any path prefix and query on the base URL.
    fn endpoint(&self) -> Result<Url, ProviderError> {
        let mut url = self.base_url.clone();
        url.path_segments_mut()
            .map_err(|()| {
                provider_error(
                    ErrorClass::Invalid,
                    None,
                    format!("base URL {} cannot take a path", self.base_url),
                )
            })?
            .pop_if_empty()
            .extend(["v1", "messages"]);
        Ok(url)
    }

    fn headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut key = HeaderValue::from_str(self.api_key.expose_secret()).map_err(|_| {
            provider_error(
                ErrorClass::Auth,
                None,
                "the API key is not a valid header value".to_owned(),
            )
        })?;
        key.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key);
        headers.insert(
            "anthropic-version",
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(headers)
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let body = serde_json::to_vec(&build_body(req)).expect("a JSON value always serializes");
        let resp = self
            .client
            .post(self.endpoint()?)
            .headers(self.headers()?)
            .body(body)
            .send()
            .await
            .map_err(|e| {
                provider_error(ErrorClass::Dropped, None, format!("request failed: {e}"))
            })?;
        let status = resp.status();
        if !status.is_success() {
            let headers = resp.headers().clone();
            let text = resp.text().await.unwrap_or_default();
            let status = Some(status.as_u16());
            return Err(provider_error(
                classify_anthropic(status, &headers, &text),
                status,
                text,
            ));
        }
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let essence = content_type.split(';').next().unwrap_or("").trim();
        if !essence.eq_ignore_ascii_case("text/event-stream") {
            return Err(provider_error(
                ErrorClass::Invalid,
                Some(status.as_u16()),
                format!("expected an event stream, got content-type {content_type:?}"),
            ));
        }
        let cache = RequestCache::new(self.id(), &req.model, req.cache_ttl);
        Ok(sse::events(resp.bytes_stream(), cache))
    }

    /// `GET /v1/models`, which costs nothing and lists the models the key can use.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        let mut url = join(&self.base_url, &["v1", "models"])?;
        url.query_pairs_mut().append_pair("limit", "1000");
        let mut headers = self.headers()?;
        headers.remove(CONTENT_TYPE);
        list_ids(&self.client, url, headers, classify_anthropic)
            .await
            .map(Some)
    }
}
