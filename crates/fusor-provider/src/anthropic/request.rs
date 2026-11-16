//! The Messages API request body. Its `tools` and `system` fields are serialized as
//! [`crate::prefix::prefix_bytes`] writes them.

use fusor_protocol::CacheTtl;
use serde_json::{Value, json};

use crate::provider::ModelRequest;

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
