//! The Responses API request body.

use std::collections::HashSet;

use fusor_protocol::{ContentBlock, Effort, Message, ProviderId, Role};
use serde_json::{Map, Value, json};

use crate::anthropic::INVALID_JSON_KEY;
use crate::cache::RequestCache;
use crate::catalogue;
use crate::provider::ModelRequest;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Wire {
    Key,
    Plan,
}

/// The `extra` key under which a text or tool-call block keeps the id of the output item
/// it came from, so the item is replayed with its id beside the reasoning that led to it.
pub const ITEM_ID_KEY: &str = "openai_item_id";

/// The tool offered as OpenAI's native `apply_patch` rather than as a function. Its calls
/// arrive as `apply_patch_call` items, become tool calls of this name with the operation as
/// input, and go back with their results as `apply_patch_call_output` items. Checked
/// against https://developers.openai.com/api/docs/guides/tools-apply-patch on 2026-11-16.
pub const APPLY_PATCH: &str = "apply_patch";

/// The operations an `apply_patch` call can hold, each with whether it needs a `diff`.
/// A copy of the tool's own rules (`fusor-tools`, `src/apply_patch.rs`: its `Op` enum and
/// input schema), which this crate cannot depend on; `fusor-agent`'s
/// `tests/patch_operation.rs` checks the two agree. OpenAI's native form gives a diff to
/// create and update a file, and none to delete one.
pub const PATCH_OPERATIONS: &[(&str, bool)] = &[
    ("create_file", true),
    ("update_file", true),
    ("delete_file", false),
];

/// Whether `input` is an `apply_patch` operation the tool would take: an object whose
/// `type` is in [`PATCH_OPERATIONS`], with a string `path`, a string `diff` where the
/// operation needs one (and a string one if present where it does not), and no other field.
pub fn is_patch_operation(input: &Value) -> bool {
    let Some(fields) = input.as_object() else {
        return false;
    };
    let op = fields.get("type").and_then(Value::as_str);
    let Some(&(_, needs_diff)) = PATCH_OPERATIONS.iter().find(|(name, _)| Some(*name) == op) else {
        return false;
    };
    let diff = match fields.get("diff") {
        Some(d) => d.is_string(),
        None => !needs_diff,
    };
    diff && fields.get("path").is_some_and(Value::is_string)
        && fields
            .keys()
            .all(|k| ["type", "path", "diff"].contains(&k.as_str()))
}

/// The model families that reason, by id prefix. Any other model, such as `gpt-4.1`,
/// rejects the `reasoning` field, so it is sent without it.
const REASONING_FAMILIES: &[&str] = &["gpt-5", "gpt-6", "o1", "o3", "o4"];

/// Whether `model` takes `reasoning` and returns reasoning items.
fn reasons(model: &str) -> bool {
    REASONING_FAMILIES.iter().any(|f| model.starts_with(f))
}

/// Every effort level, lowest first.
const EFFORTS: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::XHigh,
    Effort::Max,
];

/// The wire value of `effort` for a direct ID or a listed OpenRouter slug,
/// clamped to the highest the model accepts.
pub fn effort_for(model: &str, effort: Effort) -> &'static str {
    let listed = catalogue::MODELS
        .iter()
        .find(|row| row.references().any(|(_, id)| id == model));
    let highest = match listed {
        Some(row) => row.highest_effort,
        // Older IDs can still be priced in a personal table.
        None => match model {
            "gpt-6-sol" => Effort::Max,
            "gpt-5.5" => Effort::XHigh,
            _ => Effort::High,
        },
    };
    let rank = |e: Effort| EFFORTS.iter().position(|x| *x == e).unwrap_or(0);
    match EFFORTS[rank(effort).min(rank(highest))] {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

fn input_text(role: &str, text: &str) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]})
}

/// Adds `extra[ITEM_ID_KEY]` to `item` as `id`.
fn with_id(mut item: Value, extra: &Map<String, Value>) -> Value {
    if let Some(id) = extra.get(ITEM_ID_KEY) {
        item["id"] = id.clone();
    }
    item
}

/// One message as input items. User and system text become input messages (a system
/// message as `developer`); tool results become `function_call_output` items. Assistant
/// text becomes an output message, each tool call a `function_call`, and a `Raw` block
/// (a reasoning item) is sent exactly as received. Anthropic thinking blocks have no
/// Responses form and are left out. Only the key path sends native `apply_patch` calls.
/// `patch_calls` collects those calls' ids so their results can be told apart.
/// A patch call another destination made (`foreign`) is native only when its input is an
/// operation the tool takes ([`is_patch_operation`]): one cut off or malformed there goes as
/// a function call, so OpenAI never sees a native call that fails its own checks.
fn push_items(
    m: &Message,
    items: &mut Vec<Value>,
    patch_calls: &mut HashSet<String>,
    native: bool,
    foreign: bool,
) {
    let role = match m.role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "developer",
    };
    for block in &m.content {
        match block {
            ContentBlock::Text { text, extra } if m.role == Role::Assistant => {
                let mut item = json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text, "annotations": []}],
                });
                if extra.contains_key(ITEM_ID_KEY) {
                    item = with_id(item, extra);
                    item["status"] = json!("completed");
                }
                items.push(item);
            }
            ContentBlock::Text { text, .. } => items.push(input_text(role, text)),
            ContentBlock::ToolUse {
                id,
                name,
                input,
                extra,
            } if native && name == APPLY_PATCH && (!foreign || is_patch_operation(input)) => {
                patch_calls.insert(id.clone());
                items.push(with_id(
                    json!({"type": "apply_patch_call", "call_id": id, "status": "completed",
                           "operation": input}),
                    extra,
                ));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } if native && patch_calls.contains(tool_use_id) => items.push(json!({
                "type": "apply_patch_call_output",
                "call_id": tool_use_id,
                "status": if *is_error { "failed" } else { "completed" },
                "output": content,
            })),
            ContentBlock::ToolUse {
                id,
                name,
                input,
                extra,
            } => {
                let arguments = match input.get(INVALID_JSON_KEY).and_then(Value::as_str) {
                    Some(raw) => raw.to_owned(),
                    None => input.to_string(),
                };
                items.push(with_id(
                    json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments}),
                    extra,
                ));
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => items.push(json!({
                "type": "function_call_output",
                "call_id": tool_use_id,
                "output": content,
            })),
            ContentBlock::Raw(item) => items.push(item.clone()),
            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
        }
    }
}

/// The streaming Responses API body for `req`.
///
/// System blocks are joined into `instructions`; `max_tokens` is sent as
/// `max_output_tokens` and the effort as `reasoning.effort`, clamped to the model. It is
/// stateless (`store: false`) and asks for the encrypted reasoning so it can be replayed.
/// A model outside the reasoning families gets neither field.
/// `session_key`, when set, is sent as `prompt_cache_key`. The long cache tier asks for the
/// 12-hour lifetime (`prompt_cache_options`); the short tier is the API's 30-minute default.
pub fn build_body(req: &ModelRequest) -> Value {
    build(req, Wire::Key).0
}

/// The plan body uses function tools only and lets OpenAI set the output and cache limits.
pub fn build_plan_body(req: &ModelRequest) -> Value {
    build(req, Wire::Plan).0
}

fn add_reasoning(req: &ModelRequest, body: &mut Value) {
    if reasons(&req.model) {
        body["reasoning"] = json!({"effort": effort_for(&req.model, req.effort)});
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
}

pub(super) fn build(req: &ModelRequest, wire: Wire) -> (Value, RequestCache) {
    let instructions = req
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut input = Vec::new();
    let mut patch_calls = HashSet::new();
    let (messages, foreign) = crate::view::attributed(req, ProviderId::OpenAi);
    for (i, m) in messages.iter().enumerate() {
        let foreign = foreign.get(i).is_some_and(|f| *f);
        push_items(m, &mut input, &mut patch_calls, wire == Wire::Key, foreign);
    }
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            if wire == Wire::Key && t.name == APPLY_PATCH {
                return json!({"type": "apply_patch"});
            }
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
                "strict": false,
            })
        })
        .collect();
    if wire == Wire::Plan {
        let mut body = json!({
            "model": req.model,
            "instructions": instructions,
            "input": input,
            "tools": tools,
            "store": false,
            "stream": true,
        });
        add_reasoning(req, &mut body);
        return (body, RequestCache::provider_decided());
    }

    let cache = RequestCache::new(ProviderId::OpenAi, &req.model, req.cache_intent);
    let mut body = json!({
        "model": req.model,
        "instructions": instructions,
        "input": input,
        "tools": tools,
        "max_output_tokens": req.max_tokens,
        "store": false,
        "stream": true,
    });
    add_reasoning(req, &mut body);
    if let Some(key) = &req.session_key {
        body["prompt_cache_key"] = json!(key);
    }
    if let Some(options) = crate::cache::openai_cache_options(cache.tier) {
        body["prompt_cache_options"] = options;
    }
    (body, cache)
}
