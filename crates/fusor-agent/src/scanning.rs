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
use fusor_provider::{Access, ModelRequest, Provider, ProviderError, StreamEvent};
use fusor_secrets::{Hit, Redacted, Scanner};
use fusor_tools::envelope::MAX_ATTR_CHARS;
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

    fn access(&self) -> Access {
        self.inner.access()
    }

    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        self.inner.check().await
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
                message: format!("the request was not sent: {why}").into(),
                usage: None,
            });
        }
        self.inner.stream(req).await
    }
}

/// Why `req` must not be sent, if it must not: it holds a known value, named by its
/// variable, anywhere. Every string is scanned as it is held, not as JSON would escape it:
/// the model, each system block, and every string, number and key of each message block and tool
/// spec. A block that cannot be turned into JSON to be scanned is refused too.
fn scan_request(scanner: &Scanner, req: &ModelRequest) -> Result<(), String> {
    scan_input(scanner, &req.model, &req.system, &req.messages, &req.tools)
}

/// Apply the provider's exact backstop before retaining a prepared input,
/// even while there is no client to send it.
pub(crate) fn scan_input(
    scanner: &Scanner,
    model: &str,
    system: &[fusor_provider::SystemBlock],
    messages: &[fusor_protocol::Message],
    tools: &[fusor_protocol::ToolSpec],
) -> Result<(), String> {
    let hit = |s: &str| scanner.known_hits(s).into_iter().next().map(|h| h.kind);
    let held = |name: String| format!("it held the value of {name}");
    if let Some(k) = hit(model) {
        return Err(held(k));
    }
    if let Some(k) = system.iter().find_map(|b| hit(&b.text)) {
        return Err(held(k));
    }
    let blocks = messages.iter().flat_map(|m| &m.content);
    for value in blocks
        .map(serde_json::to_value)
        .chain(tools.iter().map(serde_json::to_value))
    {
        let value = value.map_err(|e| format!("it could not be scanned: {e}"))?;
        if let Some(k) = in_value(&value, &hit) {
            return Err(held(k));
        }
    }
    Ok(())
}

/// The first hit among the strings, numbers and keys of `v`.
pub(crate) fn in_value(v: &Value, hit: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    match v {
        Value::String(s) => hit(s),
        Value::Array(items) => items.iter().find_map(|i| in_value(i, hit)),
        Value::Object(map) => map
            .iter()
            .find_map(|(k, v)| hit(k).or_else(|| in_value(v, hit))),
        Value::Number(n) => hit(&n.to_string()),
        Value::Null | Value::Bool(_) => None,
    }
}

/// Scrub a display or log copy, including object keys and numeric secrets.
/// Preserve the JSON type of untouched numbers. Report whether anything changed
/// so a transcript can copy an unchanged line verbatim.
pub fn redact_json(scanner: &Scanner, value: &mut Value) -> bool {
    match value {
        Value::String(s) => {
            let redacted = scanner.redact(s);
            *s = redacted.text;
            !redacted.hits.is_empty()
        }
        Value::Number(n) => {
            let redacted = scanner.redact(&n.to_string());
            if redacted.hits.is_empty() {
                return false;
            }
            *value = Value::String(redacted.text);
            true
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= redact_json(scanner, item);
            }
            changed
        }
        Value::Object(map) => redact_map(scanner, map),
        Value::Null | Value::Bool(_) => false,
    }
}

fn redact_map(scanner: &Scanner, map: &mut serde_json::Map<String, Value>) -> bool {
    let mut changed = false;
    for (key, mut value) in std::mem::take(map) {
        let key = scanner.redact(&key);
        changed |= !key.hits.is_empty();
        changed |= redact_json(scanner, &mut value);
        map.insert(key.text, value);
    }
    changed
}

/// A scout can quote evidence or put a secret in its command. Scrub the
/// model output and tool call as structured data before logging, including
/// strings that the JSON encoding escapes. The actual call is still evaluated
/// exactly as requested, and the outbound request backstop sees it as written.
pub(crate) fn redact_scout_log(
    scanner: &Scanner,
    event: &fusor_protocol::LogEvent,
) -> fusor_protocol::LogEvent {
    use fusor_protocol::{ContentBlock, Decision, LogEvent};

    // Runtime field names, usage, and the request's blob address must survive
    // even if a known value happens to coincide with a schema key.
    let mut logged = event.clone();
    match &mut logged {
        LogEvent::ToolCall {
            input, decision, ..
        } => {
            redact_json(scanner, input);
            if let Decision::Deny { reason } | Decision::Ask { reason, .. } = decision {
                *reason = scanner.redact(reason).text;
            }
        }
        LogEvent::ModelTurn { message, .. } => {
            for block in &mut message.content {
                match block {
                    ContentBlock::ToolUse { input, extra, .. } => {
                        redact_json(scanner, input);
                        redact_map(scanner, extra);
                    }
                    ContentBlock::Text { text, extra }
                    | ContentBlock::Thinking {
                        thinking: text,
                        extra,
                        ..
                    }
                    | ContentBlock::RedactedThinking { data: text, extra }
                    | ContentBlock::ToolResult {
                        content: text,
                        extra,
                        ..
                    } => {
                        *text = scanner.redact(text).text;
                        redact_map(scanner, extra);
                    }
                    ContentBlock::Raw(value) => {
                        redact_json(scanner, value);
                    }
                }
            }
        }
        _ => {}
    }
    logged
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

const OPEN: &str = "<untrusted-data id=\"";
const CLOSE: &str = "</untrusted-data id=\"";
const EVENT_CLOSE: &str = "</fusor_event>";

/// `text`, built by the harness, with every secret replaced by its marker, each piece
/// redacted on its own: each envelope's body, and the text before, between and after the
/// tags. The tags, `<untrusted-data id=..>`, `</untrusted-data id=..>` and
/// `</fusor_event>`, go as they are. A PEM block with no footer runs to the end of its
/// piece, so untrusted text cannot erase a closing tag or the trusted text after it.
pub fn redact_framed(scanner: &Scanner, text: &str) -> Redacted {
    let mut out = Redacted {
        text: String::with_capacity(text.len()),
        hits: Vec::new(),
    };
    let piece = |out: &mut Redacted, from: usize, to: usize| {
        let r = scanner.redact(&text[from..to]);
        out.text.push_str(&r.text);
        out.hits.extend(r.hits.into_iter().map(|h| Hit {
            start: h.start + from,
            end: h.end + from,
            ..h
        }));
    };
    // `start` is where the text not yet redacted begins; `i` where the search for a tag goes on.
    let (mut start, mut i) = (0, 0);
    while let Some(off) = text[i..].find('<') {
        let at = i + off;
        let Some((len, nonce)) = tag_at(&text[at..]) else {
            i = at + 1;
            continue;
        };
        piece(&mut out, start, at);
        out.text.push_str(&text[at..at + len]);
        i = at + len;
        // The envelope's body runs to the first closing tag with its nonce, which never
        // occurs in the body (Ruling 59).
        if let Some(n) = nonce {
            let close = format!("{CLOSE}{n}\">");
            if let Some(k) = text[i..].find(&close).map(|k| i + k) {
                piece(&mut out, i, k);
                out.text.push_str(&close);
                i = k + close.len();
            }
        }
        start = i;
    }
    piece(&mut out, start, text.len());
    out
}

/// The length of the tag `s` starts with, if it does, and an opening tag's nonce.
fn tag_at(s: &str) -> Option<(usize, Option<&str>)> {
    if let Some(rest) = s.strip_prefix(OPEN) {
        let n = nonce(rest)?;
        // Runtime attributes, ` name="value"` each from `check_attr`'s allowlist, then `>`.
        let attrs = &rest[n.len() + 1..];
        let end = attrs
            .bytes()
            .take(MAX_ATTR_CHARS + 1)
            .position(|b| b == b'>')?;
        let attr_ok = |b: u8| b.is_ascii_alphanumeric() || b"._:/@+- =\"".contains(&b);
        attrs.as_bytes()[..end]
            .iter()
            .all(|&b| attr_ok(b))
            .then_some((OPEN.len() + n.len() + 1 + end + 1, Some(n)))
    } else if let Some(rest) = s.strip_prefix(CLOSE) {
        let n = nonce(rest)?;
        rest[n.len()..]
            .starts_with("\">")
            .then_some((CLOSE.len() + n.len() + 2, None))
    } else {
        s.starts_with(EVENT_CLOSE)
            .then_some((EVENT_CLOSE.len(), None))
    }
}

/// The 32 lowercase hex digits `rest` starts with, if a `"` follows them.
fn nonce(rest: &str) -> Option<&str> {
    let n = rest.get(..32)?;
    (n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && rest[32..].starts_with('"'))
        .then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeProvider;

    struct WithModels;

    #[async_trait]
    impl Provider for WithModels {
        fn id(&self) -> ProviderId {
            ProviderId::OpenAi
        }

        async fn stream(
            &self,
            _: &ModelRequest,
        ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
            panic!("checking models must not stream a turn")
        }

        async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
            Ok(Some(vec!["m".into()]))
        }
    }

    #[tokio::test]
    async fn the_wrapper_reports_its_inner_providers_access_and_forwards_the_check() {
        let wrap = |inner: Arc<dyn Provider>| ScanningProvider {
            inner,
            scanner: Arc::new(Scanner::empty()),
        };
        let scripted = wrap(Arc::new(FakeProvider::new(vec![]).on_plan()));
        assert_eq!(scripted.access(), Access::Plan);
        let key = wrap(Arc::new(FakeProvider::new(vec![])));
        assert_eq!(key.access(), Access::Metered);
        assert_eq!(
            wrap(Arc::new(WithModels)).check().await,
            Ok(Some(vec!["m".into()]))
        );
    }
}
