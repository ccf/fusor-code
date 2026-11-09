//! The Anthropic Messages API client.

mod request;
mod sse;

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, ProviderId};
use futures::stream::BoxStream;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::provider::{ModelRequest, Provider, ProviderError, StreamEvent};

pub use request::{build_body, parse_prefix, prefix_bytes};
pub use sse::INVALID_JSON_KEY;

/// The API version every request sends.
pub const ANTHROPIC_VERSION: &str = "2026-10-21";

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
        Self {
            base_url,
            api_key,
            client: reqwest::Client::new(),
        }
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/v1/messages",
            self.base_url.as_str().trim_end_matches('/')
        )
    }

    fn headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut key =
            HeaderValue::from_str(self.api_key.expose_secret()).map_err(|_| ProviderError {
                class: ErrorClass::Auth,
                status: None,
                message: "the API key is not a valid header value".to_owned(),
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
            .post(self.endpoint())
            .headers(self.headers()?)
            .body(body)
            .send()
            .await
            .map_err(|e| ProviderError {
                class: ErrorClass::Dropped,
                status: None,
                message: format!("request failed: {e}"),
            })?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            // Provisional class until Task 6 classifies Anthropic errors.
            return Err(ProviderError {
                class: ErrorClass::Invalid,
                status: Some(status.as_u16()),
                message: text,
            });
        }
        Ok(sse::events(resp.bytes_stream()))
    }
}
