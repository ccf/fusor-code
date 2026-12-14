//! The logged prefix: a request's system blocks and tools, serialized as one blob.
//!
//! This is Fusor's canonical, provider-neutral form (Ruling P3). It describes the
//! `ModelRequest`, not any provider's wire body, so `rebuild_requests` rebuilds requests
//! for every provider. Its bytes are those `anthropic::prefix_bytes` wrote before the move,
//! so old logs read as before: change them and every logged prefix stops matching.

use fusor_protocol::{TierFamily, ToolSpec};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::provider::{ModelRequest, SystemBlock};

fn system_json(req: &ModelRequest) -> Value {
    // The hashed record has always used Anthropic's names, even for other
    // providers. Keep the intent here, including a long request on an auto tier.
    let ttl = TierFamily::Anthropic.resolve(req.cache_intent);
    req.system
        .iter()
        .map(|b| {
            let mut block = json!({"type": "text", "text": b.text});
            if b.cache {
                block["cache_control"] = json!({"type": "ephemeral", "ttl": ttl});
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

/// The prompt prefix that a cache hit depends on: `req`'s tools and system blocks. It does
/// not depend on messages or effort.
pub fn prefix_bytes(req: &ModelRequest) -> Vec<u8> {
    let mut prefix = Map::new();
    prefix.insert("tools".to_owned(), tools_json(req));
    prefix.insert("system".to_owned(), system_json(req));
    serde_json::to_vec(&Value::Object(prefix)).expect("a JSON value always serializes")
}

/// The shape of a prefix, read back.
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
/// `cache_control` and drops the `eager_input_streaming` written with each tool.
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
