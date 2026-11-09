//! The Messages API request body, and the cacheable prefix it starts with.

use fusor_protocol::{CacheTtl, ToolSpec};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::provider::{ModelRequest, SystemBlock};

/// The `cache_control` marker for `ttl`.
fn cache_control(ttl: CacheTtl) -> Value {
    json!({"type": "ephemeral", "ttl": ttl})
}

fn system_json(req: &ModelRequest) -> Value {
    req.system
        .iter()
        .map(|b| {
            let mut block = json!({"type": "text", "text": b.text});
            if b.cache {
                block["cache_control"] = cache_control(req.cache_ttl);
            }
            block
        })
        .collect()
}

fn tools_json(req: &ModelRequest) -> Value {
    req.tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema,
                "eager_input_streaming": true,
            })
        })
        .collect()
}

/// The streaming Messages API body for `req`.
///
/// It sends adaptive thinking and an explicit effort, and never `temperature`, `top_p`,
/// `top_k`, `budget_tokens`, `tool_choice` or `fallbacks`. Cached system blocks and the
/// top-level `cache_control` (which marks the conversation tail) carry `req.cache_ttl`.
pub fn build_body(req: &ModelRequest) -> Value {
    json!({
        "model": req.model,
        "max_tokens": req.max_tokens,
        "stream": true,
        "system": system_json(req),
        "cache_control": cache_control(req.cache_ttl),
        "tools": tools_json(req),
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": req.effort},
        "messages": req.messages,
    })
}

/// The `tools` and `system` fields of [`build_body`], serialized as sent: the prompt
/// prefix that a cache hit depends on. It does not depend on messages or effort.
pub fn prefix_bytes(req: &ModelRequest) -> Vec<u8> {
    let mut prefix = Map::new();
    prefix.insert("tools".to_owned(), tools_json(req));
    prefix.insert("system".to_owned(), system_json(req));
    serde_json::to_vec(&Value::Object(prefix)).expect("a JSON value always serializes")
}

/// The wire shape of a prefix, read back.
#[derive(Deserialize)]
struct Prefix {
    tools: Vec<Map<String, Value>>,
    system: Vec<WireSystemBlock>,
}

#[derive(Deserialize)]
struct WireSystemBlock {
    text: String,
    cache_control: Option<Value>,
}

/// The inverse of [`prefix_bytes`]: recovers each block's `cache` flag from its
/// `cache_control` and drops the `eager_input_streaming` the body adds to tools.
pub fn parse_prefix(bytes: &[u8]) -> Result<(Vec<SystemBlock>, Vec<ToolSpec>), serde_json::Error> {
    let prefix: Prefix = serde_json::from_slice(bytes)?;
    let system = prefix
        .system
        .into_iter()
        .map(|b| SystemBlock {
            text: b.text,
            cache: b.cache_control.is_some(),
        })
        .collect();
    let tools = prefix
        .tools
        .into_iter()
        .map(|mut t| {
            t.remove("eager_input_streaming");
            serde_json::from_value(Value::Object(t))
        })
        .collect::<Result<_, _>>()?;
    Ok((system, tools))
}
