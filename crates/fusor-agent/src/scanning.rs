//! The secret scanner at the edges of a session (Ruling S10): the request backstop, which
//! refuses to send a request that still holds a known secret value, and the input refusal,
//! which refuses a message the user typed that holds one.
//!
//! Neither refuses on a format hit: a format can match a fixture the user asked about, and
//! format hits were already redacted where they entered.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use fusor_protocol::{ErrorClass, ProviderId};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use fusor_secrets::Scanner;
use futures::stream::BoxStream;
use serde_json::Value;

/// A provider that refuses any request holding a known secret value, and sends every other
/// one through `inner`. Every provider Fusor builds is wrapped in one.
pub struct ScanningProvider {
    pub inner: Arc<dyn Provider>,
    pub scanner: Arc<Scanner>,
}

#[async_trait]
impl Provider for ScanningProvider {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }

    /// Refuses with `Invalid`, naming the variable and never the value, before anything is
    /// sent; the turn then fails.
    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        if let Err(why) = scan_request(&self.scanner, req) {
            return Err(ProviderError {
                class: ErrorClass::Invalid,
                status: None,
                message: format!("the request was not sent: {why}"),
                usage: None,
            });
        }
        self.inner.stream(req).await
    }
}

/// Why `req` must not be sent, if it must not: it holds a known value, named by its
/// variable, anywhere. Every string is scanned as it is held, not as JSON would escape it:
/// the model, each system block, and every string and key of each message block and tool
/// spec. A block that cannot be turned into JSON to be scanned is refused too.
fn scan_request(scanner: &Scanner, req: &ModelRequest) -> Result<(), String> {
    let hit = |s: &str| scanner.known_hits(s).into_iter().next().map(|h| h.kind);
    let held = |name: String| format!("it held the value of {name}");
    if let Some(k) = hit(&req.model) {
        return Err(held(k));
    }
    if let Some(k) = req.system.iter().find_map(|b| hit(&b.text)) {
        return Err(held(k));
    }
    let blocks = req.messages.iter().flat_map(|m| &m.content);
    for value in blocks
        .map(serde_json::to_value)
        .chain(req.tools.iter().map(serde_json::to_value))
    {
        let value = value.map_err(|e| format!("it could not be scanned: {e}"))?;
        if let Some(k) = in_value(&value, &hit) {
            return Err(held(k));
        }
    }
    Ok(())
}

/// The first hit among the strings and keys of `v`.
fn in_value(v: &Value, hit: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    match v {
        Value::String(s) => hit(s),
        Value::Array(items) => items.iter().find_map(|i| in_value(i, hit)),
        Value::Object(map) => map
            .iter()
            .find_map(|(k, v)| hit(k).or_else(|| in_value(v, hit))),
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

/// A message the user typed was refused because it holds the value of the variable `name`.
/// It shows the name, never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRefused {
    pub name: String,
}

impl fmt::Display for InputRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "it holds the value of {}, a secret; remove the value and send it again",
            self.name
        )
    }
}

impl std::error::Error for InputRefused {}

/// Refuses `text`, typed by the user, if it holds a known secret value (Ruling S10): the
/// `-p` prompt and a message typed mid-session, before either is logged or journalled.
pub fn check_input(scanner: &Scanner, text: &str) -> Result<(), InputRefused> {
    match scanner.known_hits(text).into_iter().next() {
        Some(h) => Err(InputRefused { name: h.kind }),
        None => Ok(()),
    }
}
