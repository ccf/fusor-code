//! Conversation messages and their content blocks.

use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Who sent a message. `System` is used only for mid-conversation system messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    System,
}

/// One message of conversation history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

/// A tool definition as sent to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// A content block, tagged by `type` on the wire.
///
/// Assistant content is replayed byte for byte. A block whose `type` is unknown, or
/// whose known `type` carries fields this enum does not model, becomes `Raw` and is
/// written back unchanged, key order included.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    Raw(Value),
}

/// Field shapes of the known variants. `deny_unknown_fields` sends any block with an
/// extra field to `Raw`, so the extra field survives replay.
mod known {
    use serde::Deserialize;
    use serde_json::Value;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Text {
        pub text: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Thinking {
        pub thinking: String,
        pub signature: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct RedactedThinking {
        pub data: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct ToolUse {
        pub id: String,
        pub name: String,
        pub input: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct ToolResult {
        pub tool_use_id: String,
        pub content: String,
        pub is_error: bool,
    }
}

impl ContentBlock {
    /// Parses a known block from `value`, or returns `None` if it does not match
    /// one of the known shapes exactly.
    fn known(value: &Value) -> Option<Self> {
        let Value::Object(map) = value else {
            return None;
        };
        let tag = map.get("type")?.as_str()?;
        let mut rest: Map<String, Value> = map.clone();
        rest.remove("type");
        let rest = Value::Object(rest);
        let block = match tag {
            "text" => {
                let b: known::Text = serde_json::from_value(rest).ok()?;
                Self::Text { text: b.text }
            }
            "thinking" => {
                let b: known::Thinking = serde_json::from_value(rest).ok()?;
                Self::Thinking {
                    thinking: b.thinking,
                    signature: b.signature,
                }
            }
            "redacted_thinking" => {
                let b: known::RedactedThinking = serde_json::from_value(rest).ok()?;
                Self::RedactedThinking { data: b.data }
            }
            "tool_use" => {
                let b: known::ToolUse = serde_json::from_value(rest).ok()?;
                Self::ToolUse {
                    id: b.id,
                    name: b.name,
                    input: b.input,
                }
            }
            "tool_result" => {
                let b: known::ToolResult = serde_json::from_value(rest).ok()?;
                Self::ToolResult {
                    tool_use_id: b.tool_use_id,
                    content: b.content,
                    is_error: b.is_error,
                }
            }
            _ => return None,
        };
        // Replay must be byte-equal: keep the block raw unless re-serializing the
        // known variant reproduces the input's keys in the same order.
        let keys_in_order = serde_json::to_value(&block)
            .ok()
            .and_then(|v| v.as_object().map(|m| m.keys().eq(map.keys())))
            .unwrap_or(false);
        keys_in_order.then_some(block)
    }
}

impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text { text } => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("type", "text")?;
                m.serialize_entry("text", text)?;
                m.end()
            }
            Self::Thinking {
                thinking,
                signature,
            } => {
                let mut m = serializer.serialize_map(Some(3))?;
                m.serialize_entry("type", "thinking")?;
                m.serialize_entry("thinking", thinking)?;
                m.serialize_entry("signature", signature)?;
                m.end()
            }
            Self::RedactedThinking { data } => {
                let mut m = serializer.serialize_map(Some(2))?;
                m.serialize_entry("type", "redacted_thinking")?;
                m.serialize_entry("data", data)?;
                m.end()
            }
            Self::ToolUse { id, name, input } => {
                let mut m = serializer.serialize_map(Some(4))?;
                m.serialize_entry("type", "tool_use")?;
                m.serialize_entry("id", id)?;
                m.serialize_entry("name", name)?;
                m.serialize_entry("input", input)?;
                m.end()
            }
            Self::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                let mut m = serializer.serialize_map(Some(4))?;
                m.serialize_entry("type", "tool_result")?;
                m.serialize_entry("tool_use_id", tool_use_id)?;
                m.serialize_entry("content", content)?;
                m.serialize_entry("is_error", is_error)?;
                m.end()
            }
            Self::Raw(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(D::Error::custom("content block must be a JSON object"));
        }
        Ok(Self::known(&value).unwrap_or(Self::Raw(value)))
    }
}
