//! `parse_model_input` against every serde shape that buffers its input: internally tagged
//! enums, untagged enums and `#[serde(flatten)]`.

use std::collections::BTreeMap;

use fusor_protocol::plan::PlanEntry;
use fusor_protocol::task::{Flag, ModelInputError, StepId, parse_model_input};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Tagged {
    Add {
        text: String,
        #[serde(default)]
        security_sensitive: bool,
        inner: Option<Inner>,
    },
    Stop,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Inner {
    a: u32,
    #[serde(default)]
    note: Option<String>,
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[serde(untagged)]
enum Untagged {
    A { a: u32 },
    B { b: String },
}

#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
struct Flat {
    x: u32,
    #[serde(flatten)]
    inner: Inner,
}

/// Open: no closed schema, so it must never be accepted as model input.
#[derive(Debug, Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Open {
    a: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[allow(dead_code)]
struct HoldsOpen {
    open: Vec<Open>,
    labels: BTreeMap<String, u32>,
}

fn unknown<T: JsonSchema + serde::de::DeserializeOwned + std::fmt::Debug>(v: Value) -> Vec<String> {
    match parse_model_input::<T>(v) {
        Err(ModelInputError::UnknownFields(paths)) => paths,
        other => panic!("expected unknown fields, got {other:?}"),
    }
}

#[test]
fn internally_tagged_enum_refuses_unknown_fields() {
    assert_eq!(
        unknown::<Tagged>(json!({"action":"add","text":"x","securty_sensitive":true})),
        ["securty_sensitive"]
    );
    assert_eq!(
        unknown::<Tagged>(json!({"action":"add","text":"x","inner":{"a":1,"z":1}})),
        ["inner.z"]
    );
    assert_eq!(unknown::<Tagged>(json!({"action":"stop","z":1})), ["z"]);
    // An unknown tag is malformed, not an unknown field.
    assert!(matches!(
        parse_model_input::<Tagged>(json!({"action":"jump"})),
        Err(ModelInputError::Invalid(_))
    ));
}

#[test]
fn untagged_enum_refuses_unknown_fields() {
    assert_eq!(unknown::<Untagged>(json!({"a":1,"z":1})), ["z"]);
    assert_eq!(unknown::<Untagged>(json!({"b":"x","z":1})), ["z"]);
    assert!(matches!(
        parse_model_input::<Untagged>(json!({"c":1})),
        Err(ModelInputError::Invalid(_))
    ));
}

#[test]
fn flattened_struct_refuses_unknown_fields() {
    assert_eq!(unknown::<Flat>(json!({"x":1,"a":1,"z":1})), ["z"]);
}

#[test]
fn plan_entry_refuses_unknown_fields() {
    assert_eq!(
        unknown::<PlanEntry>(
            json!({"op":"add","step":"s1","text":"x","security_sensitive":false,"evil":1})
        ),
        ["evil"]
    );
    assert_eq!(
        unknown::<PlanEntry>(json!({"op":"retract","step":"s1","reason":"r","by":"s2"})),
        ["by"]
    );
}

#[test]
fn flag_refuses_unknown_fields() {
    assert_eq!(
        unknown::<Flag>(json!({"kind":"symlink","path":"a","evil":1})),
        ["evil"]
    );
    assert_eq!(
        unknown::<Flag>(json!({"kind":"ungated","evil":1})),
        ["evil"]
    );
}

#[test]
fn valid_inputs_with_null_and_default_fields_are_accepted() {
    assert_eq!(
        parse_model_input::<Tagged>(json!({"action":"add","text":"x","inner":null})).unwrap(),
        Tagged::Add {
            text: "x".into(),
            security_sensitive: false,
            inner: None
        }
    );
    assert_eq!(
        parse_model_input::<Tagged>(json!({
            "action":"add","text":"x","security_sensitive":false,
            "inner":{"a":1,"note":null}
        }))
        .unwrap(),
        Tagged::Add {
            text: "x".into(),
            security_sensitive: false,
            inner: Some(Inner { a: 1, note: None })
        }
    );
    assert_eq!(
        parse_model_input::<Flat>(json!({"x":1,"a":2,"note":null})).unwrap(),
        Flat {
            x: 1,
            inner: Inner { a: 2, note: None }
        }
    );
    assert_eq!(
        parse_model_input::<Untagged>(json!({"b":"x"})).unwrap(),
        Untagged::B { b: "x".into() }
    );
    // Defaulted fields, present with their default and absent.
    for v in [
        json!({"op":"add","step":"s1","text":"x","security_sensitive":false,"lead_owned":false}),
        json!({"op":"add","step":"s1","text":"x","security_sensitive":false}),
    ] {
        assert!(matches!(
            parse_model_input::<PlanEntry>(v).unwrap(),
            PlanEntry::Add {
                step: StepId(1),
                lead_owned: false,
                ..
            }
        ));
    }
    assert!(matches!(
        parse_model_input::<PlanEntry>(
            json!({"op":"supersede","step":"s1","by":null,"reason":"r"})
        )
        .unwrap(),
        PlanEntry::Supersede { by: None, .. }
    ));
    assert_eq!(
        parse_model_input::<Flag>(json!({"kind":"built_on_superseded","step":"s3"})).unwrap(),
        Flag::BuiltOnSuperseded { step: StepId(3) }
    );
}

#[test]
fn secret_content_keeps_its_kind_apart_from_the_tag() {
    // `kind` is the flag's tag, so the secret's kind goes on the wire as `secret_kind`.
    let f = Flag::SecretContent {
        path: "src/config.rs".into(),
        kind: "aws_access_key_id".into(),
    };
    let v = serde_json::to_value(&f).unwrap();
    assert_eq!(
        v,
        json!({"kind":"secret_content","path":"src/config.rs","secret_kind":"aws_access_key_id"})
    );
    assert_eq!(serde_json::from_value::<Flag>(v.clone()).unwrap(), f);
    assert_eq!(parse_model_input::<Flag>(v).unwrap(), f);
}

#[test]
fn ids_in_model_input_are_validated() {
    assert!(matches!(
        parse_model_input::<Flag>(json!({"kind":"built_on_superseded","step":"t3"})),
        Err(ModelInputError::Invalid(_))
    ));
}

#[test]
fn a_type_without_a_closed_schema_is_refused() {
    for v in [json!({"a":1}), json!({"open":[{"a":1}],"labels":{"k":1}})] {
        let open = if v.get("open").is_some() {
            parse_model_input::<HoldsOpen>(v).map(|_| ())
        } else {
            parse_model_input::<Open>(v).map(|_| ())
        };
        assert!(
            matches!(open, Err(ModelInputError::OpenSchema(_))),
            "{open:?}"
        );
    }
}

#[test]
fn several_unknown_fields_are_all_reported() {
    let brief = json!({
        "kind":"edit","goal":"g","files":[],"constraints":[],
        "acceptance":[{"command":"c","timeout_s":1,"c":1}],"may_edit_tests":false,
        "capabilities":{},"budget":{"usd_cents":1,"wall_clock_s":1,"b":1},"a":1
    });
    assert_eq!(
        unknown::<fusor_protocol::task::TaskBrief>(brief),
        ["a", "acceptance.0.c", "budget.b"]
    );
}

#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[allow(dead_code)]
struct Node {
    name: String,
    children: Vec<Node>,
    by_name: BTreeMap<String, Inner>,
    maybe: Option<Inner>,
    pair: Option<(u32, Inner)>,
}

#[test]
fn references_recursion_maps_options_and_tuples_are_walked() {
    let v = json!({
        "name": "root",
        "children": [{
            "name": "kid", "children": [], "by_name": {}, "maybe": null, "pair": null, "z1": 1
        }],
        "by_name": {"k": {"a": 1, "z2": 1}},
        "maybe": {"a": 1, "z3": 1},
        "pair": [1, {"a": 1, "z4": 1}]
    });
    assert_eq!(
        unknown::<Node>(v),
        ["by_name.k.z2", "children.0.z1", "maybe.z3", "pair.1.z4"]
    );
    let ok = json!({
        "name": "root", "children": [], "by_name": {"k": {"a": 1}}, "maybe": null,
        "pair": [1, {"a": 2, "note": null}]
    });
    assert!(parse_model_input::<Node>(ok).is_ok());
}

#[test]
fn type_errors_are_invalid_not_unknown() {
    assert!(matches!(
        parse_model_input::<Inner>(json!({"a": "one"})),
        Err(ModelInputError::Invalid(_))
    ));
    assert!(matches!(
        parse_model_input::<Inner>(json!(null)),
        Err(ModelInputError::Invalid(_))
    ));
}

/// A hand-written schema that combines two closed objects with `allOf`, which the walk does
/// not follow.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct Combined {
    a: u32,
    b: u32,
}

impl JsonSchema for Combined {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Combined".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "allOf": [
                {"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": false},
                {"type": "object", "properties": {"b": {"type": "integer"}}, "additionalProperties": false}
            ]
        })
    }
}

#[test]
fn a_schema_with_all_of_is_refused() {
    let got = parse_model_input::<Combined>(json!({"a": 1, "b": 2, "z": 3}));
    assert!(
        matches!(got, Err(ModelInputError::OpenSchema(_))),
        "{got:?}"
    );
}

/// Both branches require `a`; only `B` names `b`. serde rejects `A` for `{"a": 1, ...}`
/// because `a` is not a string there.
#[derive(Debug, PartialEq, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
#[serde(untagged)]
enum Overlap {
    A { a: String },
    B { a: u32, b: String },
}

#[test]
fn untagged_branch_choice_prefers_the_branch_naming_every_key() {
    // `A` fits first but does not name `b`; `B` names every key, so nothing is unknown.
    assert_eq!(
        parse_model_input::<Overlap>(json!({"a": 1, "b": "x"})).unwrap(),
        Overlap::B {
            a: 1,
            b: "x".into()
        }
    );
    // When no branch names every key, the unknown keys are those of the branch naming the
    // most: `b` is not reported, because `B` names it.
    assert_eq!(unknown::<Overlap>(json!({"a": "s", "z": 1})), ["z"]);
    assert_eq!(unknown::<Overlap>(json!({"a": 1, "b": "x", "z": 1})), ["z"]);
}
