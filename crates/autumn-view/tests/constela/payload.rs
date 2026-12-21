//! Payloads, driven through documents: whatever JSON a handler's payload
//! evaluates to reaches the parser.

use autumn_view::Action;
use autumn_view::View;
use autumn_view::constela::{MAX_PAYLOAD_BYTES, codes};
use serde_json::{Value, json};

use crate::support::{Act, button, lit, lowered, refused};

/// A toggle button whose payload is the literal `payload`.
fn toggle_with(payload: Value) -> Value {
    button("Toggle", "toggle", Some(lit(payload)))
}

#[test]
fn an_oversized_payload_is_refused_before_parsing() {
    // A well-formed one-field object, one byte over the cap.
    let pad = MAX_PAYLOAD_BYTES - r#"{"id":""}"#.len() + 1;
    let (_, message) = refused(
        toggle_with(json!({ "id": "x".repeat(pad) })),
        codes::PAYLOAD,
    );
    assert!(message.contains("over the limit"), "{message}");
}

#[test]
fn a_nested_object_or_array_is_refused_at_depth_one() {
    for payload in [json!({ "id": [1] }), json!({ "id": { "n": 1 } })] {
        refused(toggle_with(payload), codes::PAYLOAD);
    }
}

#[test]
fn a_null_value_is_refused() {
    refused(toggle_with(json!({ "id": null })), codes::PAYLOAD);
}

#[test]
fn a_non_object_payload_is_refused() {
    for payload in [json!(3), json!("3"), json!([3]), json!(true), Value::Null] {
        refused(toggle_with(payload.clone()), codes::PAYLOAD);
    }
}

#[test]
fn a_repeated_key_is_refused() {
    // A document's payload is a JSON object, so it cannot repeat a key; the
    // parser's own refusal is in its unit tests. A payload map whose key
    // differs only in case is two fields, and the second is not one the
    // action takes.
    refused(toggle_with(json!({ "id": 1, "ID": 1 })), codes::PAYLOAD);
}

#[test]
fn more_than_sixteen_fields_are_refused() {
    let fields: serde_json::Map<String, Value> =
        (0..=16).map(|i| (format!("f{i}"), json!(1))).collect();
    let (_, message) = refused(toggle_with(Value::Object(fields)), codes::PAYLOAD);
    assert!(message.contains("more than 16 fields"), "{message}");
}

#[test]
fn a_bad_field_name_is_refused() {
    for name in ["Id", "a b", ""] {
        let (_, message) = refused(toggle_with(json!({ name: 1 })), codes::PAYLOAD);
        assert!(message.contains("field"), "{message}");
    }
}

#[test]
fn an_overlong_value_is_refused() {
    let long = "1".repeat(autumn_view::action::MAX_VALUE_LEN + 1);
    refused(toggle_with(json!({ "id": long })), codes::PAYLOAD);
}

#[test]
fn a_payload_map_and_a_literal_object_lower_alike() {
    let map = button("Toggle", "toggle", Some(json!({ "id": lit(4) })));
    let literal = toggle_with(json!({ "id": 4 }));
    let as_string = toggle_with(json!({ "id": "4" }));
    for view in [map, literal, as_string] {
        let View::Button { action, .. } = lowered(view) else {
            panic!("not a button")
        };
        assert_eq!(Act::from_ref(&action), Ok(Act::Toggle(4)));
    }
}
