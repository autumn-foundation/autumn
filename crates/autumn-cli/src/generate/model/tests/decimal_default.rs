//! Decimal field defaults.

use super::*;

// ── decimal field: --default (issue #1038) ─────────────────────────────────

#[test]
fn decimal_default_within_precision_and_scale_is_accepted() {
    let fields = parse_fields(&["price:decimal{12,2}".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["price=19.99".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        metadata.defaults().get("price").map(String::as_str),
        Some("19.99")
    );
}

#[test]
fn decimal_default_rejected_when_integer_part_overflows_precision() {
    // decimal{2,2} leaves no integer digits, so a value >= 1 would overflow at migrate time.
    let fields = parse_fields(&["amount:decimal{2,2}".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["amount=1".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("integer digit"), "got: {msg}");
}

#[test]
fn decimal_default_rejected_when_fractional_part_exceeds_scale() {
    // decimal{3,2} only allows 2 fractional digits; a third significant
    // digit would silently round away rather than storing exactly.
    let fields = parse_fields(&["amount:decimal{3,2}".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["amount=1.999".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("fractional digit"), "got: {msg}");
}

#[test]
fn decimal_default_tolerates_insignificant_trailing_zeros() {
    // "1.500" has one significant fractional digit, so a scale-2 column accepts it.
    let fields = parse_fields(&["amount:decimal{4,2}".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["amount=1.500".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        metadata.defaults().get("amount").map(String::as_str),
        Some("1.500")
    );
}
