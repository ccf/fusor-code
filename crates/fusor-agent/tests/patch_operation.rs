//! The provider's copy of the `apply_patch` operations agrees with the tool's own rules.
//! The provider crate cannot depend on the tools crate, so the check lives here, in a crate
//! that depends on both.

use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::openai::{APPLY_PATCH, PATCH_OPERATIONS, is_patch_operation};
use fusor_tools::ToolRegistry;
use serde_json::{Value, json};

fn registry() -> ToolRegistry {
    ToolRegistry::sidekick_for(&ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    })
}

fn schema() -> Value {
    let spec = registry()
        .specs()
        .into_iter()
        .find(|s| s.name == APPLY_PATCH);
    spec.expect("the OpenAI sidekick offers apply_patch")
        .input_schema
}

#[test]
fn the_provider_knows_exactly_the_operations_the_tool_takes() {
    let schema = schema();
    let mut tool: Vec<&str> = schema["properties"]["type"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let mut provider: Vec<&str> = PATCH_OPERATIONS.iter().map(|(name, _)| *name).collect();
    tool.sort_unstable();
    provider.sort_unstable();
    assert_eq!(provider, tool);
}

#[test]
fn every_field_the_tool_requires_or_allows_is_a_string_the_provider_checks() {
    let schema = schema();
    let fields = schema["properties"].as_object().unwrap();
    for (field, rule) in fields {
        assert_eq!(rule["type"], "string", "{field}");
    }
    let mut allowed: Vec<&str> = fields.keys().map(String::as_str).collect();
    allowed.sort_unstable();
    assert_eq!(allowed, ["diff", "path", "type"]);
    assert_eq!(schema["additionalProperties"], false);
    for (op, _) in PATCH_OPERATIONS {
        let full = json!({"type": op, "path": "a.txt", "diff": ""});
        assert!(is_patch_operation(&full), "{op}");
        for required in schema["required"].as_array().unwrap() {
            let mut short = full.clone();
            short
                .as_object_mut()
                .unwrap()
                .remove(required.as_str().unwrap());
            assert!(!is_patch_operation(&short), "{op} without {required}");
        }
    }
}

#[test]
fn every_operation_the_provider_sends_native_is_one_the_tool_runs() {
    let registry = registry();
    let tool = registry.get(APPLY_PATCH).unwrap();
    for (op, needs_diff) in PATCH_OPERATIONS {
        let mut inputs = vec![json!({"type": op, "path": "a.txt", "diff": "+a\n"})];
        if !needs_diff {
            inputs.push(json!({"type": op, "path": "a.txt"}));
        }
        for input in inputs {
            assert!(is_patch_operation(&input), "{input}");
            // The tool names no call for an input it would refuse.
            let calls = tool.canonical(&input).unwrap();
            assert!(!calls.is_empty(), "{input}");
        }
    }
}
