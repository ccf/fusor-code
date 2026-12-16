//! The OpenRouter client: OpenAI-compatible Chat Completions for every upstream
//! (Ruling P6), with a sticky `session_id`, data collection denied, optional
//! zero-data-retention routing and cache markers for Claude upstreams.
//!
//! Checked against OpenRouter's public documentation on 2026-11-16:
//! - request and response fields, usage and streaming:
//!   https://openrouter.ai/docs/api/reference/overview
//! - `provider.data_collection`, `zdr` and `order`:
//!   https://openrouter.ai/docs/guides/routing/provider-selection
//! - `session_id`, `cache_control` and its `ttl`, cache usage fields:
//!   https://openrouter.ai/docs/guides/best-practices/prompt-caching
//! - `reasoning.effort` and `reasoning_details`:
//!   https://openrouter.ai/docs/guides/best-practices/reasoning-tokens
//! - error codes and mid-stream errors:
//!   https://openrouter.ai/docs/api/reference/errors-and-debugging

mod request;
mod sse;

use std::time::Duration;

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, ProviderId};
use futures::stream::BoxStream;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::anthropic::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT};
use crate::errors::classify_openrouter;
use crate::provider::{
    ModelRequest, Provider, ProviderError, StreamEvent, join, list_ids, wire_bytes,
};

pub use request::{build_body, claude_upstream};

fn provider_error(class: ErrorClass, status: Option<u16>, message: String) -> ProviderError {
    ProviderError {
        class,
        status,
        message: message.into(),
        usage: None,
    }
}

/// Streams OpenRouter chat completions. `Debug` never shows the key.
#[derive(Debug)]
pub struct OpenRouterProvider {
    base_url: Url,
    api_key: SecretString,
    zdr: bool,
    client: reqwest::Client,
}

impl OpenRouterProvider {
    /// A client for the API at `base_url`, such as `https://openrouter.ai/api`. `zdr`
    /// restricts routing to zero-data-retention endpoints.
    pub fn new(base_url: Url, api_key: SecretString, zdr: bool) -> Self {
        Self::with_timeouts(
            base_url,
            api_key,
            zdr,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_READ_TIMEOUT,
        )
    }

    /// As [`OpenRouterProvider::new`], with the connect and per-read timeouts given. A
    /// timeout surfaces as a `Dropped` error.
    pub fn with_timeouts(
        base_url: Url,
        api_key: SecretString,
        zdr: bool,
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
            zdr,
            client,
        }
    }

    /// `{base_url}/v1/chat/completions`, keeping any path prefix and query on the base URL.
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
            .extend(["v1", "chat", "completions"]);
        Ok(url)
    }

    fn headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose_secret()))
            .map_err(|_| {
            provider_error(
                ErrorClass::Auth,
                None,
                "the API key is not a valid header value".to_owned(),
            )
        })?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(headers)
    }
}

#[async_trait]
impl Provider for OpenRouterProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenRouter
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let (body, cache) = request::build(req, self.zdr);
        let resp = self
            .client
            .post(self.endpoint()?)
            .headers(self.headers()?)
            .body(wire_bytes(body))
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
                classify_openrouter(status, &headers, &text),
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
        Ok(sse::events(resp.bytes_stream(), cache))
    }

    /// `GET /v1/key` tests the key, since the model list needs none; then `GET /v1/models`
    /// lists the models OpenRouter routes to, in its slugs. Both cost nothing.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        let mut headers = self.headers()?;
        headers.remove(CONTENT_TYPE);
        let key = join(&self.base_url, &["v1", "key"])?;
        list_ids(
            &self.client,
            key,
            headers.clone(),
            classify_openrouter,
            crate::provider::data_ids,
        )
        .await?;
        let models = join(&self.base_url, &["v1", "models"])?;
        list_ids(
            &self.client,
            models,
            headers,
            classify_openrouter,
            crate::provider::data_ids,
        )
        .await
        .map(Some)
    }
}
