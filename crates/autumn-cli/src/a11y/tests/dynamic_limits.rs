//! Escape hatches and dynamic markup limits.

use super::*;

// ── Escape-hatch / dynamic limits ──────────────────────────────────────

#[test]
fn typed_primitive_splice_is_not_flagged() {
    // `(Img::new(..))` is a splice, not an `img` element.
    let src = wrap(r"(autumn_web::a11y::Img::new(src, alt))");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn fully_dynamic_splice_is_not_flagged() {
    let src = wrap(r"(rendered_widget)");
    assert!(findings_for(&src).is_empty());
}

#[test]
fn element_inside_control_block_is_still_scanned() {
    let src = wrap(r#"@if show { img src="x.png"; }"#);
    assert_eq!(rule_ids(&src), vec!["image-alt"]);
}

#[test]
fn match_arm_pattern_named_input_is_not_flagged() {
    // An `@match` arm pattern named `input` is not an `<input>` element.
    let src = wrap(r#"@match field { input => { "text" } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn match_arm_body_real_input_is_still_flagged() {
    // The arm body is still scanned.
    let src = wrap(r"@match x { A => { input; } }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn match_arm_with_guard_does_not_misparse() {
    // A guard between the pattern and `=>` is skipped with the pattern.
    let src = wrap(r#"@match x { A if ready => { "ok" } B => { "no" } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn match_multiple_arms_scan_each_body() {
    // Only markup in arm bodies counts: the `input` pattern does not flag, the
    // alt-less `<img>` body does.
    let src = wrap(r#"@match k { input => { "a" } other => { img src="x.png"; } }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["image-alt"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn let_initializer_struct_literal_is_not_parsed_as_markup() {
    // `@let props = Field { input: true };` is a struct literal, not markup.
    let src = wrap(r#"@let props = Field { input: true }; div { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn let_binding_does_not_suppress_real_input_elsewhere() {
    // A real unlabeled `<input>` after the `@let` is still flagged.
    let src = wrap(r#"@let props = Field { input: true }; input type="text" id="name";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn let_with_plain_initializer_does_not_crash() {
    // A plain (non-struct) `@let` initializer parses without panicking.
    let src = wrap(r#"@let x = foo(); div { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn let_after_control_reaches_its_skip_handler() {
    // Only `@else` continues a control chain: a following `@let` is still skipped
    // as Rust, not read as markup.
    let src = wrap(r#"@if show { "ok" } @let props = Field { input: true };"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_else_chain_still_parses_and_flags_real_input() {
    // An `@if … @else …` chain parses across the `@else`; the `@if` body is scanned.
    let src = wrap(r#"@if c { input; } @else { "x" }"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn while_body_element_is_scanned() {
    // A `@while` body is markup and is scanned.
    let src = wrap(r"@while more { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn for_struct_pattern_is_not_parsed_as_markup() {
    // Braces in a `@for` pattern (`@for Field { input, .. } in fields`) are not
    // markup.
    let src = wrap(r#"@for Field { input, label } in fields { "row" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn for_body_real_input_is_still_flagged() {
    // The `@for` pattern is skipped, but the body is still scanned.
    let src = wrap(r"@for x in items { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn if_let_struct_pattern_is_not_parsed_as_markup() {
    // The struct pattern brace in `@if let Field { input } = props` is not markup.
    let src = wrap(r#"@if let Field { input } = props { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn while_let_struct_pattern_is_not_parsed_as_markup() {
    let src = wrap(r#"@while let Field { input } = next() { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_let_body_real_input_is_still_flagged() {
    // The `if let` pattern is skipped, but the body is scanned.
    let src = wrap(r"@if let Some(x) = maybe { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn if_block_expression_condition_is_not_parsed_as_markup() {
    // maud parses the condition with `parse_without_eager_brace`, so in
    // `@if { input } { body }` the first brace is the condition, the last the body.
    let src = wrap(r#"@if { input } { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_block_expression_condition_body_is_still_scanned() {
    // The body after a block-expression condition is still scanned.
    let src = wrap(r"@if { ready } { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn else_if_block_expression_condition_is_not_parsed_as_markup() {
    // The block-expression handling also applies across an `@else if` chain.
    let src = wrap(r#"@if a { "a" } @else if { input } { "b" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_body_then_sibling_block_still_scans_body() {
    // `@if a { body } { sibling }`: `a` is the condition, so the first brace is the
    // body and the second a sibling block. Both are scanned.
    let src = wrap(r"@if a { input; } { button { } }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name", "label"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn match_block_expression_scrutinee_is_not_parsed_as_markup() {
    // In `@match { input } { arms }` the first brace is the scrutinee, not markup.
    let src = wrap(r#"@match { input } { A => { "a" } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn match_block_expression_scrutinee_arm_body_still_scanned() {
    let src = wrap(r"@match { flag } { A => { input; } }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn if_match_condition_arm_list_is_not_parsed_as_markup() {
    // A `match` in the `@if` condition owns its arm-list brace; the body is the
    // final `{ "ok" }`.
    let src = wrap(r#"@if match state { input => true, _ => false } { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_simple_condition_body_input_still_flagged() {
    // A plain `@if cond { body }` still scans the body.
    let src = wrap(r"@if cond { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn while_comparison_condition_body_is_scanned() {
    // `@while x > 0 { button { } }`: the comparison is the condition and the
    // body is scanned — the empty button is flagged.
    let src = wrap(r"@while x > 0 { button { } }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn if_macro_condition_is_not_parsed_as_markup() {
    // A macro call in the condition (`@if ready! { input } { "ok" }`) owns its
    // group: its `input` is not an element, and the final `{ "ok" }` is the body.
    let src = wrap(r#"@if ready! { input } { "ok" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_macro_condition_body_is_still_scanned() {
    // The body after the macro's group is still scanned.
    let src = wrap(r"@if ready! { input } { button { } }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn if_non_macro_condition_body_input_still_flagged() {
    // Without a macro, the body's input is still flagged.
    let src = wrap(r"@if cond { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}
