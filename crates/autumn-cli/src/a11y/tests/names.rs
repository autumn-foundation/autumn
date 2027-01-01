//! Maud tag names, shorthand and attribute names.

use super::*;

// ── element tag names: custom `-` / namespaced `:` ──────────────────────

#[test]
fn custom_hyphenated_tag_is_not_flagged() {
    // `x-input` is one custom tag that matches no rule, not a phantom `<input>`.
    let src = wrap(r"x-input;");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn custom_hyphenated_tag_with_body_is_not_flagged() {
    // `x-button { }` is one custom tag, not a `<button>`.
    let src = wrap(r"x-button { }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn namespaced_colon_tag_is_not_flagged() {
    // A colon-namespaced tag `svg:rect` is one `HtmlName`, matching no rule.
    let src = wrap(r"svg:rect;");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn plain_input_tag_is_still_flagged() {
    // A plain `input;` is still flagged.
    let src = wrap(r"input;");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn plain_button_tag_is_still_flagged() {
    // A plain empty `button { }` is still flagged for a missing name.
    let src = wrap(r"button { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── maud class/id shorthand (dynamic + toggled) ─────────────────────────

#[test]
fn dynamic_class_shorthand_does_not_orphan_body() {
    // A dynamic class `.(expr)` is consumed, so the button keeps its "Save" body.
    let src = wrap(r#"button.(cls) { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn dynamic_class_shorthand_empty_button_still_flagged() {
    // The shorthand is consumed, but a genuinely empty button is still caught.
    let src = wrap(r"button.(cls) { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn toggled_class_shorthand_does_not_orphan_body() {
    // A toggled class `.name[cond]` must be consumed along with its bracket.
    let src = wrap(r#"a.icon[active] href="/x" { "Home" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn toggled_class_shorthand_empty_link_still_flagged() {
    let src = wrap(r#"a.icon[active] href="/x" { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["link-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn dynamic_id_shorthand_is_treated_as_dynamic() {
    // A dynamic id `#(expr)` cannot be matched to a label, like `id=(expr)`.
    // The space before `#` is required: Rust 2021 reserves `input#`.
    let src = wrap(r#"input #(field_id) type="text";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn static_id_shorthand_matches_label_for() {
    // A static `#id` shorthand records an id that a `<label for>` can match.
    let src = wrap(r#"label for="name" { "Name" } input #name type="text";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn unlabeled_id_shorthand_input_is_flagged() {
    // A static `#id` shorthand with no matching label is still flagged.
    let src = wrap(r#"input #name type="text";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

// ── maud implicit-div leading shorthand (no explicit tag) ───────────────

#[test]
fn leading_class_shorthand_is_implicit_div_not_input() {
    // `.input { }` is an implicit `<div class="input">`, not an `<input>`.
    let src = wrap(r".input { }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn leading_id_shorthand_is_implicit_div_not_button() {
    // `#button { }` is an implicit `<div id="button">`, not a `<button>`.
    let src = wrap(r"#button { }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn leading_class_shorthand_with_text_is_implicit_div() {
    // `.input { "x" }` is still an implicit `<div>`.
    let src = wrap(r#".input { "x" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn implicit_div_wrapping_real_input_still_flags_inner_input() {
    // The implicit `<div>`'s body is still scanned.
    let src = wrap(r".card { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

// ── maud markup-valued class shorthand (`.@if c { "x" }`) ────────────────

#[test]
fn markup_valued_class_shorthand_does_not_truncate_button() {
    // `.@if primary { "primary" }` is the class value; the button's body is the
    // following `{ "Save" }`.
    let src = wrap(r#"button.@if primary { "primary" } { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn markup_valued_class_shorthand_empty_button_still_flagged() {
    // A genuinely empty body is still flagged.
    let src = wrap(r#"button.@if primary { "primary" } { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn markup_valued_class_shorthand_before_attr_and_body_is_clean() {
    // After a control class value the anchor keeps its `href` and its text.
    let src = wrap(r#"a.@if c { "x" } href="/y" { "Link" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn splice_valued_class_shorthand_stays_clean() {
    let src = wrap(r#"button.(dynamic_class) { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

// ── colon-qualified maud names (x-on:click, data:foo, svg:path) ─────────

#[test]
fn colon_qualified_attr_name_does_not_orphan_button_body() {
    // `x-on:click` is one attribute name. Stopping at the `:` would end the element
    // and orphan its `{ "Save" }` body.
    let src = wrap(r#"button x-on:click="save" { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn colon_qualified_attr_name_empty_button_still_flagged() {
    // A genuinely empty button is still flagged.
    let src = wrap(r#"button x-on:click="save" { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn colon_qualified_attr_on_link_is_clean() {
    // A `data:foo` attribute does not truncate the anchor.
    let src = wrap(r#"a href="/x" data:foo="y" { "Link" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

// ── numeric maud name fragments (.col-12, data-1, x-2) ──────────────────

#[test]
fn numeric_class_shorthand_does_not_orphan_button_body() {
    // Name fragments may be integers: `.col-12` is one class name.
    let src = wrap(r#"button.col-12 { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn numeric_attr_name_does_not_orphan_button_body() {
    // `data-1` is one attribute name.
    let src = wrap(r#"button data-1="x" { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn numeric_class_shorthand_on_link_is_clean() {
    // The anchor keeps its `href` and text after a numeric class.
    let src = wrap(r#"a.col-6 href="/x" { "Link" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn numeric_class_shorthand_empty_button_still_flagged() {
    // A genuinely empty body is still flagged.
    let src = wrap(r"button.col-12 { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn plain_empty_button_without_numeric_name_still_flagged() {
    let src = wrap(r"button { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── quoted (string-literal) attribute names ─────────────────────────────

#[test]
fn quoted_attr_name_does_not_orphan_button_body() {
    // maud accepts a string-literal attribute name (`"@click"`); the button's
    // `{ "Save" }` body is still parsed.
    let src = wrap(r#"button "@click"="save" { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn quoted_aria_label_provides_accessible_name() {
    // A quoted `"aria-label"` names the input like the ident form.
    let src = wrap(r#"input "aria-label"="Search";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn quoted_non_name_attr_consumed_empty_button_still_flagged() {
    let src = wrap(r#"button "data-x"="y" { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── control-valued / markup-valued attributes (`attr=@if …`) ────────────

#[test]
fn match_valued_attr_does_not_truncate_button() {
    // A control-valued attribute (`class=@match state { … }`) is consumed, so the
    // button's `{ "Save" }` body is parsed.
    let src = wrap(r#"button class=@match state { _ => "primary" } { "Save" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_valued_attr_after_real_attr_stays_clean() {
    // An `@if`-valued attribute after `href` does not truncate the anchor.
    let src = wrap(r#"a href="/x" class=@if hot { "hot" } { "Link" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn if_valued_attr_empty_button_still_flagged() {
    // A genuinely empty body is still flagged.
    let src = wrap(r#"button class=@if c { "x" } { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn match_valued_attr_then_id_unlabeled_input_still_flagged() {
    // The `id="q"` after the control value is parsed; with no label it is flagged.
    let src = wrap(r#"input class=@match s { _ => "c" } id="q";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}
