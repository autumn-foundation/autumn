//! The payload of a binding, read as the fields of an action.
//!
//! Constela serializes a handler's payload to JSON text
//! ([`EventBinding::payload_json`](autumn_web::constela::EventBinding::payload_json)).
//! An autumn-view action carries string fields, so the payload must be a flat
//! object whose values are strings, numbers or booleans. Anything else is
//! refused, never flattened or guessed at.
//!
//! The parser bounds what it reads before it reads it: the byte count is
//! checked first, and the visitors accept one level of nesting only. A value
//! that opens an array or an object fails at its first token, so a payload
//! nested ten thousand deep costs one token, not a recursion.

use std::fmt;

use autumn_view::action::MAX_FIELDS;
use serde::Deserializer as _;
use serde::de::{self, MapAccess, Visitor};

/// The longest payload this crate parses, in bytes.
///
/// Sixteen fields of a few hundred bytes each fit. `ActionRef` caps a value
/// at 4096 bytes, but a button's payload is an id or two.
pub const MAX_PAYLOAD_BYTES: usize = 8 * 1024;

/// Why a payload was refused. The message names the rule it breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadError(String);

impl fmt::Display for PayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The fields of a payload, in the order they were written, each value as
/// text: a string as itself, a number as JSON writes it, a boolean as `true`
/// or `false`.
///
/// `None` is no payload, which is no fields.
pub fn parse(json: Option<&str>) -> Result<Vec<(String, String)>, PayloadError> {
    let Some(json) = json else {
        return Ok(Vec::new());
    };
    if json.len() > MAX_PAYLOAD_BYTES {
        return Err(PayloadError(format!(
            "the payload is {} bytes, over the limit of {MAX_PAYLOAD_BYTES}",
            json.len()
        )));
    }
    let mut deserializer = serde_json::Deserializer::from_str(json);
    let fields = deserializer
        .deserialize_map(FieldsVisitor)
        .map_err(|err| PayloadError(err.to_string()))?;
    deserializer
        .end()
        .map_err(|err| PayloadError(err.to_string()))?;
    Ok(fields)
}

/// The top level: an object of at most [`MAX_FIELDS`] distinct keys.
struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Vec<(String, String)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "an object of at most {MAX_FIELDS} fields whose values are strings, numbers or booleans"
        )
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut fields: Vec<(String, String)> = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.len() >= MAX_FIELDS {
                return Err(de::Error::custom(format!(
                    "the payload has more than {MAX_FIELDS} fields"
                )));
            }
            if fields.iter().any(|(seen, _)| *seen == key) {
                return Err(de::Error::custom(format!(
                    "field {:?} appears more than once",
                    crate::error::excerpt(&key)
                )));
            }
            let Scalar(value) = map.next_value()?;
            fields.push((key, value));
        }
        Ok(fields)
    }
}

/// One value: a string, a number or a boolean, as text.
struct Scalar(String);

impl<'de> de::Deserialize<'de> for Scalar {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ScalarVisitor)
    }
}

/// Accepts scalars only. It implements neither `visit_seq` nor `visit_map`,
/// so serde's defaults refuse an array or an object before reading into it.
struct ScalarVisitor;

impl Visitor<'_> for ScalarVisitor {
    type Value = Scalar;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string, a number or a boolean (a field value may not be null, an array or an object)")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Scalar, E> {
        Ok(Scalar(v.to_string()))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Scalar, E> {
        Ok(Scalar(v.to_string()))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Scalar, E> {
        Ok(Scalar(v.to_string()))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Scalar, E> {
        // JSON text never holds a non-finite number, so `from_f64` succeeds.
        // It is still checked rather than assumed.
        serde_json::Number::from_f64(v)
            .map(|n| Scalar(n.to_string()))
            .ok_or_else(|| E::custom("a number is not finite"))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Scalar, E> {
        Ok(Scalar(v.to_owned()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Scalar, E> {
        Ok(Scalar(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn fields(json: &str) -> Result<Vec<(String, String)>, PayloadError> {
        parse(Some(json))
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn no_payload_is_no_fields() {
        assert_eq!(parse(None), Ok(Vec::new()));
        assert_eq!(fields("{}"), Ok(Vec::new()));
    }

    #[test]
    fn numbers_render_as_json_numbers() {
        assert_eq!(
            fields(r#"{"a":7,"b":-3,"c":1.5,"d":18446744073709551615,"e":1e21,"f":true,"g":"x"}"#),
            Ok(pairs(&[
                ("a", "7"),
                ("b", "-3"),
                ("c", "1.5"),
                ("d", "18446744073709551615"),
                ("e", "1e+21"),
                ("f", "true"),
                ("g", "x"),
            ]))
        );
    }

    #[test]
    fn scalar_visitor_rejects_a_seq_without_descending() {
        // Deeper than any recursive parser's stack, and far over serde_json's
        // own recursion limit: the visitor refuses at the first `[`, so the
        // message is a type error, not a recursion one.
        let deep = format!(r#"{{"a":{}{}}}"#, "[".repeat(4000), "]".repeat(4000));
        let err = fields(&deep).expect_err("nested");
        assert!(err.0.contains("invalid type: sequence"), "{err}");
        let err = fields(r#"{"a":{"b":1}}"#).expect_err("nested");
        assert!(err.0.contains("invalid type: map"), "{err}");
    }

    #[test]
    fn null_and_non_objects_are_refused() {
        assert!(fields(r#"{"a":null}"#).is_err());
        for top in ["null", "1", r#""x""#, "[]", "true", "[1]"] {
            assert!(fields(top).is_err(), "{top}");
        }
    }

    #[test]
    fn repeats_trailing_input_and_too_many_fields_are_refused() {
        assert!(fields(r#"{"a":1,"a":2}"#).is_err());
        assert!(fields(r#"{"a":1} {}"#).is_err());
        let sixteen: Vec<String> = (0..MAX_FIELDS).map(|i| format!(r#""f{i}":1"#)).collect();
        assert!(fields(&format!("{{{}}}", sixteen.join(","))).is_ok());
        let seventeen: Vec<String> = (0..=MAX_FIELDS).map(|i| format!(r#""f{i}":1"#)).collect();
        assert!(fields(&format!("{{{}}}", seventeen.join(","))).is_err());
    }

    #[test]
    fn the_byte_cap_is_checked_before_parsing() {
        // Exactly at the cap parses; one byte over is refused even though it
        // is valid JSON.
        let pad = MAX_PAYLOAD_BYTES - r#"{"a":""}"#.len();
        let at = format!(r#"{{"a":"{}"}}"#, "x".repeat(pad));
        assert_eq!(at.len(), MAX_PAYLOAD_BYTES);
        assert!(fields(&at).is_ok());
        let over = format!(r#"{{"a":"{}"}}"#, "x".repeat(pad + 1));
        let err = fields(&over).expect_err("over the cap");
        assert!(err.0.contains("over the limit"), "{err}");
    }

    /// A JSON value of any shape, nesting a few levels.
    fn any_json() -> impl Strategy<Value = serde_json::Value> {
        let leaf = prop_oneof![
            Just(serde_json::Value::Null),
            any::<bool>().prop_map(serde_json::Value::Bool),
            any::<i64>().prop_map(|n| serde_json::json!(n)),
            any::<f64>()
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(|f| serde_json::json!(f)),
            ".{0,12}".prop_map(serde_json::Value::String),
        ];
        leaf.prop_recursive(4, 32, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
                prop::collection::btree_map("[a-z]{1,3}", inner, 0..20)
                    .prop_map(|m| serde_json::Value::Object(m.into_iter().collect())),
            ]
        })
    }

    fn is_flat_scalar_object(value: &serde_json::Value) -> bool {
        value.as_object().is_some_and(|map| {
            map.len() <= MAX_FIELDS
                && map
                    .values()
                    .all(|v| v.is_string() || v.is_number() || v.is_boolean())
        })
    }

    proptest! {
        #[test]
        fn prop_payload_parser_is_total_and_ok_only_for_flat_scalar_objects(value in any_json()) {
            let json = value.to_string();
            let parsed = parse(Some(&json));
            prop_assert_eq!(
                parsed.is_ok(),
                is_flat_scalar_object(&value) && json.len() <= MAX_PAYLOAD_BYTES,
                "{}", json
            );
            if let (Ok(fields), Some(map)) = (parsed, value.as_object()) {
                prop_assert_eq!(fields.len(), map.len());
                for (key, text) in fields {
                    let original = &map[&key];
                    let expected = original
                        .as_str()
                        .map_or_else(|| original.to_string(), str::to_owned);
                    prop_assert_eq!(text, expected);
                }
            }
        }

        #[test]
        fn prop_payload_parser_never_panics_on_any_text(text in ".{0,64}") {
            let _ = parse(Some(&text));
        }
    }
}
