//! Conversation messages and their content blocks.

use serde::de::{DeserializeOwned, Error as _};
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
/// Assistant content is replayed with every field and value preserved. A known `type`
/// parses into its typed variant, and every field the variant does not model goes into
/// `extra` in received order. An unknown `type`, or any non-object value, becomes `Raw`
/// and is written back unchanged. Key order within known blocks (modelled fields first,
/// then `extra`) and JSON escape and number formatting may be normalised.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    Text {
        text: String,
        extra: Map<String, Value>,
    },
    Thinking {
        thinking: String,
        signature: String,
        extra: Map<String, Value>,
    },
    RedactedThinking {
        data: String,
        extra: Map<String, Value>,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        extra: Map<String, Value>,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
        extra: Map<String, Value>,
    },
    Raw(Value),
}

/// Splits a block's fields into the modelled ones, deserialized as `T`, and the rest,
/// kept in received order.
fn split<T: DeserializeOwned>(
    map: Map<String, Value>,
    modelled: &[&str],
) -> Result<(T, Map<String, Value>), serde_json::Error> {
    let mut known = Map::new();
    let mut extra = Map::new();
    for (k, v) in map {
        if k == "type" {
            continue;
        }
        if modelled.contains(&k.as_str()) {
            known.insert(k, v);
        } else {
            extra.insert(k, v);
        }
    }
    Ok((serde_json::from_value(Value::Object(known))?, extra))
}

/// Field shapes of the known variants.
mod known {
    use serde::Deserialize;
    use serde_json::Value;

    #[derive(Deserialize)]
    pub struct Text {
        pub text: String,
    }

    #[derive(Deserialize)]
    pub struct Thinking {
        pub thinking: String,
        pub signature: String,
    }

    #[derive(Deserialize)]
    pub struct RedactedThinking {
        pub data: String,
    }

    #[derive(Deserialize)]
    pub struct ToolUse {
        pub id: String,
        pub name: String,
        pub input: Value,
    }

    #[derive(Deserialize)]
    pub struct ToolResult {
        pub tool_use_id: String,
        pub content: String,
        pub is_error: bool,
    }
}

impl ContentBlock {
    /// Parses a block object. Errors if it has no string `type`, or if a known type's
    /// modelled fields are missing or mistyped.
    fn from_object(map: Map<String, Value>) -> Result<Self, serde_json::Error> {
        let Some(Value::String(tag)) = map.get("type") else {
            return Err(serde_json::Error::custom(
                "content block object has no string `type`",
            ));
        };
        Ok(match tag.as_str() {
            "text" => {
                let (b, extra): (known::Text, _) = split(map, &["text"])?;
                Self::Text {
                    text: b.text,
                    extra,
                }
            }
            "thinking" => {
                let (b, extra): (known::Thinking, _) = split(map, &["thinking", "signature"])?;
                Self::Thinking {
                    thinking: b.thinking,
                    signature: b.signature,
                    extra,
                }
            }
            "redacted_thinking" => {
                let (b, extra): (known::RedactedThinking, _) = split(map, &["data"])?;
                Self::RedactedThinking {
                    data: b.data,
                    extra,
                }
            }
            "tool_use" => {
                let (b, extra): (known::ToolUse, _) = split(map, &["id", "name", "input"])?;
                Self::ToolUse {
                    id: b.id,
                    name: b.name,
                    input: b.input,
                    extra,
                }
            }
            "tool_result" => {
                let (b, extra): (known::ToolResult, _) =
                    split(map, &["tool_use_id", "content", "is_error"])?;
                Self::ToolResult {
                    tool_use_id: b.tool_use_id,
                    content: b.content,
                    is_error: b.is_error,
                    extra,
                }
            }
            _ => Self::Raw(Value::Object(map)),
        })
    }
}

/// Writes `extra` after the modelled fields and closes the map.
fn end_with_extra<M: SerializeMap>(
    mut m: M,
    extra: &Map<String, Value>,
) -> Result<M::Ok, M::Error> {
    for (k, v) in extra {
        m.serialize_entry(k, v)?;
    }
    m.end()
}

impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Text { text, extra } => {
                let mut m = serializer.serialize_map(Some(2 + extra.len()))?;
                m.serialize_entry("type", "text")?;
                m.serialize_entry("text", text)?;
                end_with_extra(m, extra)
            }
            Self::Thinking {
                thinking,
                signature,
                extra,
            } => {
                let mut m = serializer.serialize_map(Some(3 + extra.len()))?;
                m.serialize_entry("type", "thinking")?;
                m.serialize_entry("thinking", thinking)?;
                m.serialize_entry("signature", signature)?;
                end_with_extra(m, extra)
            }
            Self::RedactedThinking { data, extra } => {
                let mut m = serializer.serialize_map(Some(2 + extra.len()))?;
                m.serialize_entry("type", "redacted_thinking")?;
                m.serialize_entry("data", data)?;
                end_with_extra(m, extra)
            }
            Self::ToolUse {
                id,
                name,
                input,
                extra,
            } => {
                let mut m = serializer.serialize_map(Some(4 + extra.len()))?;
                m.serialize_entry("type", "tool_use")?;
                m.serialize_entry("id", id)?;
                m.serialize_entry("name", name)?;
                m.serialize_entry("input", input)?;
                end_with_extra(m, extra)
            }
            Self::ToolResult {
                tool_use_id,
                content,
                is_error,
                extra,
            } => {
                let mut m = serializer.serialize_map(Some(4 + extra.len()))?;
                m.serialize_entry("type", "tool_result")?;
                m.serialize_entry("tool_use_id", tool_use_id)?;
                m.serialize_entry("content", content)?;
                m.serialize_entry("is_error", is_error)?;
                end_with_extra(m, extra)
            }
            Self::Raw(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Object(map) => Self::from_object(map).map_err(D::Error::custom),
            other => Ok(Self::Raw(other)),
        }
    }
}
