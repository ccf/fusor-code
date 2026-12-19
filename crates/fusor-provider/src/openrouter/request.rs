//! The Chat Completions request body OpenRouter takes for every upstream (Ruling P6).

use fusor_protocol::{CacheTier, ContentBlock, Effort, Message, ProviderId, Role, TierFamily};
use serde_json::{Value, json};

use crate::anthropic::INVALID_JSON_KEY;
use crate::cache::RequestCache;
use crate::openai::effort_for;
use crate::provider::ModelRequest;

/// Whether the upstream is Anthropic's, by its `anthropic/` slug (or the `~anthropic/`
/// latest-alias form). Only those take explicit `cache_control`; the others cache by
/// themselves.
pub fn claude_upstream(model: &str) -> bool {
    crate::cache::family(ProviderId::OpenRouter, model) == TierFamily::Anthropic
}

/// Only Claude takes explicit breakpoints. Its default five minutes omits the TTL.
fn cache_control(tier: CacheTier) -> Option<Value> {
    match tier {
        CacheTier::M5 => Some(json!({"type": "ephemeral"})),
        CacheTier::H1 => Some(json!({"type": "ephemeral", "ttl": tier})),
        _ => None,
    }
}

/// Use the exact slug for listed routes. On other routes, pass Claude effort
/// through, use the direct limit for GPT and cap unknown models at `high`.
fn effort(model: &str, e: Effort) -> &'static str {
    if crate::catalogue::find(ProviderId::OpenRouter, model).is_some() {
        return effort_for(model, e);
    }
    let claude = claude_upstream(model);
    let id = model.rsplit_once('/').map_or(model, |(_, id)| id);
    if !claude && id.starts_with("gpt-") {
        return effort_for(id, e);
    }
    match e {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::XHigh if claude => "xhigh",
        Effort::Max if claude => "max",
        _ => "high",
    }
}

/// Whether a `Raw` block is an OpenRouter reasoning detail (`reasoning.text`,
/// `reasoning.encrypted` or `reasoning.summary`).
fn reasoning_detail(v: &Value) -> bool {
    v["type"]
        .as_str()
        .is_some_and(|t| t.starts_with("reasoning."))
}

/// The system prompt as the first message. For a Claude upstream it is a list of text
/// parts with the cached ones marked; otherwise the blocks are joined into one string.
fn system_message(req: &ModelRequest, control: Option<&Value>) -> Option<Value> {
    if req.system.is_empty() {
        return None;
    }
    let content = if let Some(control) = control {
        req.system
            .iter()
            .map(|b| {
                let mut part = json!({"type": "text", "text": b.text});
                if b.cache {
                    part["cache_control"] = control.clone();
                }
                part
            })
            .collect()
    } else {
        json!(
            req.system
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n\n")
        )
    };
    Some(json!({"role": "system", "content": content}))
}

/// One message as Chat Completions messages. An assistant turn is one message: its text,
/// its tool calls and its reasoning details, sent back unchanged and in order. A user turn
/// is a `tool` message per tool result, then its text, if any. Anthropic thinking blocks
/// have no form here and are left out.
fn push_messages(m: &Message, out: &mut Vec<Value>) {
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut details = Vec::new();
    for block in &m.content {
        match block {
            ContentBlock::Text { text: t, .. } => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(t);
            }
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                let arguments = match input.get(INVALID_JSON_KEY).and_then(Value::as_str) {
                    Some(raw) => raw.to_owned(),
                    None => input.to_string(),
                };
                calls.push(json!({"id": id, "type": "function",
                    "function": {"name": name, "arguments": arguments}}));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => out.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content})),
            ContentBlock::Raw(v) if reasoning_detail(v) => details.push(v.clone()),
            ContentBlock::Raw(_)
            | ContentBlock::Thinking { .. }
            | ContentBlock::RedactedThinking { .. } => {}
        }
    }
    match m.role {
        Role::Assistant => {
            if text.is_empty() && calls.is_empty() && details.is_empty() {
                return;
            }
            let mut msg = json!({"role": "assistant",
                "content": if text.is_empty() { Value::Null } else { json!(text) }});
            if !calls.is_empty() {
                msg["tool_calls"] = json!(calls);
            }
            if !details.is_empty() {
                msg["reasoning_details"] = json!(details);
            }
            out.push(msg);
        }
        Role::User | Role::System if !text.is_empty() => {
            let role = if m.role == Role::User {
                "user"
            } else {
                "system"
            };
            out.push(json!({"role": role, "content": text}));
        }
        Role::User | Role::System => {}
    }
}

/// The streaming Chat Completions body for `req`.
///
/// `session_key`, when set, is sent as `session_id`, so OpenRouter keeps the conversation
/// on one upstream endpoint while its cache is warm. `provider` always denies data
/// collection and never sets `order` (which turns sticky routing off); `zdr` restricts
/// routing to zero-data-retention endpoints. A Claude upstream gets `cache_control` with
/// the request's tier on each cached system block and at the top level, where OpenRouter
/// moves the breakpoint forward with the conversation; an OpenAI upstream on the long tier
/// gets `prompt_cache_options` asking for 12 hours.
pub fn build_body(req: &ModelRequest, zdr: bool) -> Value {
    build(req, zdr).0
}

pub(super) fn build(req: &ModelRequest, zdr: bool) -> (Value, RequestCache) {
    let cache = RequestCache::new(ProviderId::OpenRouter, &req.model, req.cache_intent);
    let control = cache_control(cache.tier);
    let mut messages: Vec<Value> = system_message(req, control.as_ref()).into_iter().collect();
    for m in crate::view::messages(req, ProviderId::OpenRouter).iter() {
        push_messages(m, &mut messages);
    }
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            json!({"type": "function", "function": {
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
            }})
        })
        .collect();
    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "max_tokens": req.max_tokens,
        "stream": true,
        "reasoning": {"effort": effort(&req.model, req.effort)},
        "provider": {"data_collection": "deny", "zdr": zdr},
    });
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    if let Some(key) = &req.session_key {
        body["session_id"] = json!(key);
    }
    if let Some(control) = control {
        body["cache_control"] = control;
    } else if let Some(options) = crate::cache::openai_cache_options(cache.tier) {
        body["prompt_cache_options"] = options;
    }
    (body, cache)
}
