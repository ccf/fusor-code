//! The OpenAI Responses API client (Ruling P5).
//!
//! It runs statelessly: `store: false`, with the encrypted reasoning included and each
//! reasoning item replayed verbatim as `ContentBlock::Raw`, so tool turns stay valid.
//!
//! Checked against OpenAI's public documentation on 2026-11-15:
//! - request fields, input items, `reasoning.effort` values and `ResponseUsage`:
//!   https://developers.openai.com/api/reference/resources/responses/methods/create
//! - streaming events: https://developers.openai.com/api/docs/guides/streaming-responses
//! - cache reads and writes in usage: https://developers.openai.com/api/docs/guides/prompt-caching
//! - per-model effort values: https://developers.openai.com/api/docs/models/gpt-6-luna,
//!   .../models/gpt-6-sol and .../models/gpt-5.5
//! - error codes: https://developers.openai.com/api/docs/guides/error-codes
//! - the native `apply_patch` tool, its call and its output (2026-11-16):
//!   https://developers.openai.com/api/docs/guides/tools-apply-patch

mod plan;
mod request;
mod sse;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, ProviderId};
use futures::stream::BoxStream;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::anthropic::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_READ_TIMEOUT};
use crate::errors::classify_openai;
use crate::provider::{
    Access, ModelRequest, Provider, ProviderError, StreamEvent, join, list_ids, wire_bytes,
};

use plan::PlanAccess;
pub use plan::{PlanStop, PlanTokenSource};
pub use request::{
    APPLY_PATCH, ITEM_ID_KEY, PATCH_OPERATIONS, build_body, build_plan_body, effort_for,
    is_patch_operation,
};

fn provider_error(class: ErrorClass, status: Option<u16>, message: String) -> ProviderError {
    ProviderError {
        class,
        status,
        message: message.into(),
        usage: None,
    }
}

enum Auth {
    Key {
        base_url: Url,
        api_key: SecretString,
        client: reqwest::Client,
    },
    Plan(PlanAccess),
}

/// Streams Responses API responses. `Debug` never shows a key or token.
pub struct OpenAiProvider {
    auth: Auth,
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.auth {
            Auth::Key { base_url, .. } => f
                .debug_struct("OpenAiProvider")
                .field("base_url", base_url)
                .finish(),
            Auth::Plan(_) => f.write_str("OpenAiProvider(plan)"),
        }
    }
}

impl OpenAiProvider {
    /// A client for the API at `base_url`, such as `https://api.openai.com`.
    pub fn new(base_url: Url, api_key: SecretString) -> Self {
        Self::with_timeouts(
            base_url,
            api_key,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_READ_TIMEOUT,
        )
    }

    /// As [`OpenAiProvider::new`], with the connect and per-read timeouts given. A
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
            auth: Auth::Key {
                base_url,
                api_key,
                client,
            },
        }
    }

    /// A plan client for OpenAI's fixed API origin.
    pub fn plan(source: Arc<dyn PlanTokenSource>) -> Self {
        Self {
            auth: Auth::Plan(PlanAccess::new(source)),
        }
    }

    /// For tests with an HTTP server on 127.0.0.1 and an explicit port.
    #[cfg(any(test, feature = "test-util"))]
    pub fn plan_at_loopback(base: Url, source: Arc<dyn PlanTokenSource>) -> Self {
        Self {
            auth: Auth::Plan(PlanAccess::at_loopback(base, source)),
        }
    }

    /// `{base_url}/v1/responses`, keeping any path prefix and query on the base URL.
    fn endpoint(base_url: &Url) -> Result<Url, ProviderError> {
        let mut url = base_url.clone();
        url.path_segments_mut()
            .map_err(|()| {
                provider_error(
                    ErrorClass::Invalid,
                    None,
                    format!("base URL {} cannot take a path", base_url),
                )
            })?
            .pop_if_empty()
            .extend(["v1", "responses"]);
        Ok(url)
    }

    fn headers(api_key: &SecretString) -> Result<HeaderMap, ProviderError> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", api_key.expose_secret()))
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
impl Provider for OpenAiProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }

    fn access(&self) -> Access {
        match &self.auth {
            Auth::Key { .. } => Access::Metered,
            Auth::Plan(_) => Access::Plan,
        }
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let (base_url, api_key, client) = match &self.auth {
            Auth::Plan(plan) => return plan.stream(req).await,
            Auth::Key {
                base_url,
                api_key,
                client,
            } => (base_url, api_key, client),
        };
        let (body, cache) = request::build(req, request::Wire::Key);
        let resp = client
            .post(Self::endpoint(base_url)?)
            .headers(Self::headers(api_key)?)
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
                classify_openai(status, &headers, &text),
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
        Ok(sse::events(resp.bytes_stream(), cache, request::Wire::Key))
    }

    /// `GET /v1/models`, which costs nothing and lists the available models.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        let (base_url, api_key, client) = match &self.auth {
            Auth::Plan(plan) => return plan.models().await.map(Some),
            Auth::Key {
                base_url,
                api_key,
                client,
            } => (base_url, api_key, client),
        };
        let url = join(base_url, &["v1", "models"])?;
        let mut headers = Self::headers(api_key)?;
        headers.remove(CONTENT_TYPE);
        list_ids(
            client,
            url,
            headers,
            classify_openai,
            crate::provider::model_ids,
        )
        .await
        .map(Some)
    }
}
